//! Bounded lowering of one verified native GFX10 vertex + pixel shader pair to Metal.
//!
//! The 102 pipeline states created against root signature `0x14bb20000` share one native
//! program: a 64-word VS that transforms a fetched `POSITION0` vertex by two constant-buffer
//! rows, and a 64-word PS that exports four constant-buffer dwords to `mrt0`. This module
//! decodes both straight-line GFX10 instruction streams with an opcode-and-field decoder that is
//! limited to the instructions the pair uses, rejects any other instruction or binding, and
//! emits Metal Shading Language for the two stages. The translated MSL reads the two root-table
//! CBV slots this program names; the D3D12 layer resolves those slots and binds their bytes at
//! draw time.
//!
//! The pixel shader base code exports two packed FP16 pairs. The stage data carries the
//! compiler's full 32-bit export variant (variant 9) at the MRT0 patch offset; lowering applies
//! that patch before decoding, exactly as the hardware graphics pipeline does for an RGBA8
//! target.

use crate::native_shader::{NativeProgram, NativeStage, NativeStageKind};

pub(crate) const VERTEX_ENTRY: &str = "elvora_vertex_main";
pub(crate) const FRAGMENT_ENTRY: &str = "elvora_fragment_main";

const TARGET_CODE_WORDS: usize = 64;
const DRAW_PS_CODE_WORDS: usize = 80;
const VS_INPUT_BYTES: usize = 0x24;
const VS_OUTPUT_COUNT: usize = 0x188;
const PS_INPUT_COUNT: usize = 0x124;
const PS_INPUTS_AT: usize = 0x24;
const PS_PATCH_SIZE: usize = 0x148;
const PS_PATCHES: usize = 0x14c;
const PATCH_FULL: usize = 9;
const PATCH_SLOT_DWORDS: usize = 10;
const PATCH_BYTES: usize = 4 + 10 * PATCH_SLOT_DWORDS * 4;
const MRT_COUNT: usize = 8;
const PS_STAGE_BYTES: usize = PS_PATCHES + MRT_COUNT * PATCH_BYTES;

const OP_S_ENDPGM: u32 = 0xbf81_0000;
const OP_S_CODE_END: u32 = 0xbf9f_0000;
const INLINE_ZERO: u32 = 128;
const INLINE_ONE: u32 = 242;
const SMEM_TABLE_BASE_SGPR: u32 = 8;
const SMEM_DATA_SGPR: u32 = 0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InputLayoutElement {
    pub semantic_name: String,
    pub semantic_index: u32,
    pub format: u32,
    pub input_slot: u32,
    pub aligned_offset: u32,
    pub slot_class: u32,
    pub step_rate: u32,
}

/// The translated MSL and the concrete binding facts a draw needs to supply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LoweredProgram {
    pub source: String,
    pub vertex_entry: &'static str,
    pub fragment_entry: &'static str,
    /// Root-table descriptor slot the vertex stage reads through its CBV.
    pub vs_table_slot: u32,
    /// Bytes of constant data the vertex stage declares.
    pub vs_constant_bytes: u32,
    /// Root-table descriptor slot the pixel stage reads through its CBV.
    pub ps_table_slot: u32,
    /// Bytes of constant data the pixel stage declares.
    pub ps_constant_bytes: u32,
    /// Byte offset of the `POSITION0` element inside one vertex.
    pub vs_input_offset: u32,
    /// DXGI format of the `POSITION0` element.
    pub vs_input_format: u32,
    /// Byte offset just past the last vertex byte the VS fetches from one vertex.
    pub vs_input_end: u32,
}

/// Lowers the verified 64-word VS + 64-word PS pair with the D3D12 input layout the pipeline
/// state carries. Any other program, instruction, binding, or semantic layout is refused with
/// a reason instead of a guessed translation.
pub(crate) fn lower_native_program(
    program: &NativeProgram,
    input_layout: &[InputLayoutElement],
) -> Result<LoweredProgram, String> {
    if program.stages.len() != 2 {
        return Err(format!(
            "lowering supports exactly two native stages, found {}",
            program.stages.len()
        ));
    }
    let vs = program
        .stages
        .iter()
        .find(|stage| stage.stage == NativeStageKind::Vs)
        .ok_or_else(|| "native program has no VS stage".to_owned())?;
    let ps = program
        .stages
        .iter()
        .find(|stage| stage.stage == NativeStageKind::Ps)
        .ok_or_else(|| "native program has no PS stage".to_owned())?;
    if vs.code.len() == TARGET_CODE_WORDS && ps.code.len() == DRAW_PS_CODE_WORDS {
        return lower_draw_program(program, input_layout, vs, ps);
    }
    if vs.code.len() != TARGET_CODE_WORDS || ps.code.len() != TARGET_CODE_WORDS {
        return Err(format!(
            "lowering is gated to the verified 64+64 and 64+80 native shader pairs (VS={}, PS={})",
            vs.code.len(),
            ps.code.len()
        ));
    }

    let (usage, row, mask, vgpr, highest) = vs_input_row(vs)?;
    if (usage, row, mask, vgpr, highest) != (6, 0, 0x3, 4, 1) {
        return Err(format!(
            "VS input row usage={usage} row={row} mask=0x{mask:x} vgpr={vgpr} highest={highest} is not the lowered POSITION0 layout"
        ));
    }
    validate_input_layout(input_layout)?;
    let input_offset = input_layout[0].aligned_offset;
    validate_root_layout(vs, 0, 0)?;
    validate_root_layout(ps, 8, 1)?;
    validate_ps_stage_data(ps)?;

    let patched_ps = patch_pixel_code(ps)?;

    let vs_translation = translate_stage(
        vs,
        &vs.code,
        StageRole::Vertex,
        InputSeeding::ConstantPair,
        false,
    )?;
    let ps_translation = translate_stage(
        ps,
        &patched_ps,
        StageRole::Pixel,
        InputSeeding::None,
        false,
    )?;
    if vs_translation.vertex_fetches != 1 {
        return Err("VS does not contain exactly one vertex-fetch call marker".to_owned());
    }
    if vs_translation.position.is_none() {
        return Err("VS has no position export".to_owned());
    }
    if ps_translation.mrt0.is_none() {
        return Err("PS has no mrt0 export".to_owned());
    }
    if vs_translation.tables.len() != 1 || ps_translation.tables.len() != 1 {
        return Err("lowered stages must each name exactly one CBV table slot".to_owned());
    }
    let (&vs_slot, &vs_dwords) = vs_translation
        .tables
        .iter()
        .next()
        .expect("one VS table");
    let (&ps_slot, &ps_dwords) = ps_translation
        .tables
        .iter()
        .next()
        .expect("one PS table");
    if vs_slot != 0 || ps_slot != 1 {
        return Err(format!(
            "unexpected constant table slots VS={vs_slot} PS={ps_slot}"
        ));
    }

    let source = assemble_msl(
        &vs_translation,
        &ps_translation,
        vs_slot,
        vs_dwords,
        ps_slot,
        ps_dwords,
        input_offset,
    );
    Ok(LoweredProgram {
        source,
        vertex_entry: VERTEX_ENTRY,
        fragment_entry: FRAGMENT_ENTRY,
        vs_table_slot: vs_slot,
        vs_constant_bytes: vs_dwords * 4,
        ps_table_slot: ps_slot,
        ps_constant_bytes: ps_dwords * 4,
        vs_input_offset: input_offset,
        vs_input_format: input_layout[0].format,
        vs_input_end: input_offset + 8,
    })
}

fn vs_input_row(stage: &NativeStage) -> Result<(u8, u8, u8, u8, u8), String> {
    if stage.inputs != 1 || stage.outputs != 0 {
        return Err(format!(
            "VS staging counts inputs={} outputs={} are not the lowered single-input pair",
            stage.inputs, stage.outputs
        ));
    }
    if stage.stage_data.len() < VS_OUTPUT_COUNT + 4 {
        return Err("VS stage data is truncated".to_owned());
    }
    if u32_at(&stage.stage_data, VS_OUTPUT_COUNT)? != 0 {
        return Err("VS stage data carries unexpected outputs".to_owned());
    }
    let row = stage
        .stage_data
        .get(VS_INPUT_BYTES..VS_INPUT_BYTES + 5)
        .ok_or_else(|| "VS input row is truncated".to_owned())?;
    Ok((row[0], row[1], row[2], row[3], row[4]))
}

fn validate_input_layout(layout: &[InputLayoutElement]) -> Result<(), String> {
    if layout.len() != 1 {
        return Err(format!(
            "lowering needs exactly one D3D12 input-layout element, found {}",
            layout.len()
        ));
    }
    let element = &layout[0];
    if !element.semantic_name.eq_ignore_ascii_case("POSITION") || element.semantic_index != 0 {
        return Err(format!(
            "input-layout element is {}{}, not POSITION0 (format={} slot={} offset={} class={} step_rate={})",
            element.semantic_name,
            element.semantic_index,
            element.format,
            element.input_slot,
            element.aligned_offset,
            element.slot_class,
            element.step_rate
        ));
    }
    if element.format != 16 {
        return Err(format!(
            "POSITION0 format {} is not DXGI_FORMAT_R32G32_FLOAT (16)",
            element.format
        ));
    }
    if element.input_slot != 0 || element.slot_class != 0 || element.step_rate != 0 {
        return Err(format!(
            "POSITION0 slot={} class={} step_rate={} is not per-vertex slot 0",
            element.input_slot, element.slot_class, element.step_rate
        ));
    }
    if !element.aligned_offset.is_multiple_of(4) {
        return Err(format!(
            "POSITION0 offset {} is not 4-byte aligned",
            element.aligned_offset
        ));
    }
    Ok(())
}

/// Lowers the verified 64-word VS + 80-word PS triangle pair used by the first frame's draw.
fn lower_draw_program(
    _program: &NativeProgram,
    input_layout: &[InputLayoutElement],
    vs: &NativeStage,
    ps: &NativeStage,
) -> Result<LoweredProgram, String> {
    validate_draw_input_layout(input_layout)?;
    validate_draw_vs_stage(vs)?;
    validate_draw_ps_stage_data(ps)?;
    validate_draw_root_layout(vs, ps)?;
    let patched_ps = patch_pixel_code(ps)?;
    let vs_translation = translate_stage(
        vs,
        &vs.code,
        StageRole::Vertex,
        InputSeeding::VertexAttributes,
        false,
    )?;
    let ps_translation = translate_stage(
        ps,
        &patched_ps,
        StageRole::Pixel,
        InputSeeding::None,
        true,
    )?;
    if vs_translation.vertex_fetches != 1 {
        return Err("draw VS does not contain exactly one vertex-fetch call marker".to_owned());
    }
    if vs_translation.position.is_none() {
        return Err("draw VS has no position export".to_owned());
    }
    if vs_translation.vs_export_color.is_none() {
        return Err("draw VS has no COLOR0 export".to_owned());
    }
    if ps_translation.mrt0.is_none() {
        return Err("draw PS has no mrt0 export".to_owned());
    }
    if !vs_translation.tables.is_empty() {
        return Err("draw VS must not load a constant buffer".to_owned());
    }
    if ps_translation.tables.len() != 1 {
        return Err("draw PS must name exactly one CBV table slot".to_owned());
    }
    let (&ps_slot, &ps_dwords) = ps_translation
        .tables
        .iter()
        .next()
        .expect("one PS table");
    if ps_slot != 0 || ps_dwords != 12 {
        return Err(format!(
            "draw PS unexpected constant table slot={ps_slot} dwords={ps_dwords}"
        ));
    }
    let source = assemble_draw_msl(&vs_translation, &ps_translation, ps_slot, ps_dwords);
    Ok(LoweredProgram {
        source,
        vertex_entry: VERTEX_ENTRY,
        fragment_entry: FRAGMENT_ENTRY,
        vs_table_slot: 0,
        vs_constant_bytes: 0,
        ps_table_slot: ps_slot,
        ps_constant_bytes: ps_dwords * 4,
        vs_input_offset: 0,
        vs_input_format: 6,
        vs_input_end: 24,
    })
}

fn validate_draw_input_layout(layout: &[InputLayoutElement]) -> Result<(), String> {
    if layout.len() != 3 {
        return Err(format!(
            "draw lowering needs exactly three input-layout elements, found {}",
            layout.len()
        ));
    }
    let expected = [
        ("POSITION", 0u32, 6u32, 0u32, 0u32),
        ("COLOR", 0u32, 28u32, 0u32, 12u32),
        ("TEXCOORD", 0u32, 16u32, 0u32, 16u32),
    ];
    for (index, (semantic, semantic_index, format, slot, offset)) in
        expected.into_iter().enumerate()
    {
        let element = &layout[index];
        if !element.semantic_name.eq_ignore_ascii_case(semantic)
            || element.semantic_index != semantic_index
            || element.format != format
            || element.input_slot != slot
            || element.aligned_offset != offset
            || element.slot_class != 0
            || element.step_rate != 0
        {
            return Err(format!(
                "draw input-layout element {index} is {}{} format={} slot={} offset={} class={} step_rate={}, not the verified attribute",
                element.semantic_name,
                element.semantic_index,
                element.format,
                element.input_slot,
                element.aligned_offset,
                element.slot_class,
                element.step_rate
            ));
        }
    }
    Ok(())
}

fn validate_draw_vs_stage(stage: &NativeStage) -> Result<(), String> {
    if stage.inputs != 3 || stage.outputs != 2 {
        return Err(format!(
            "draw VS staging counts inputs={} outputs={} are not the verified three-input two-output shape",
            stage.inputs, stage.outputs
        ));
    }
    if stage.stage_data.len() < VS_OUTPUT_COUNT + 4 {
        return Err("draw VS stage data is truncated".to_owned());
    }
    if u32_at(&stage.stage_data, VS_OUTPUT_COUNT)? != 2 {
        return Err("draw VS stage data does not carry two outputs".to_owned());
    }
    let inputs: [u8; 15] = [6, 0, 7, 4, 2, 6, 1, 0x0f, 8, 3, 6, 2, 3, 12, 1];
    let outputs: [u8; 12] = [6, 1, 0, 0, 0, 0, 6, 2, 1, 0, 0, 0];
    if stage.stage_data.get(VS_INPUT_BYTES..VS_INPUT_BYTES + inputs.len())
        != Some(inputs.as_slice())
        || stage.stage_data.get(0xc8..0xc8 + outputs.len()) != Some(outputs.as_slice())
    {
        return Err("draw VS stage data rows are not the verified POSITION0/COLOR0/TEXCOORD0 layout".to_owned());
    }
    Ok(())
}

fn validate_draw_ps_stage_data(stage: &NativeStage) -> Result<(), String> {
    if stage.inputs != 1 || stage.export_patches != 1 {
        return Err(format!(
            "draw PS counts inputs={} export_patches={} are not the verified one-input pair",
            stage.inputs, stage.export_patches
        ));
    }
    if stage.stage_data.len() < PS_STAGE_BYTES {
        return Err("draw PS stage data is truncated".to_owned());
    }
    if u32_at(&stage.stage_data, PS_INPUT_COUNT)? != 1 {
        return Err("draw PS stage data does not carry one input".to_owned());
    }
    let input: [u8; 8] = [6, 1, 0x0f, 0, 0, 0, 1, 2];
    if stage.stage_data.get(PS_INPUTS_AT..PS_INPUTS_AT + input.len()) != Some(input.as_slice()) {
        return Err("draw PS input row is not the verified interpolated COLOR0 input".to_owned());
    }
    if u32_at(&stage.stage_data, 0x134)? != 2 || u32_at(&stage.stage_data, 0x138)? != 0x10 {
        return Err("draw PS interpolation state is not the verified form".to_owned());
    }
    if u32_at(&stage.stage_data, PS_PATCH_SIZE)? != 6 {
        return Err("draw PS export patch size is not six dwords".to_owned());
    }
    if u32_at(&stage.stage_data, PS_PATCHES)? != 28 {
        return Err("draw PS MRT0 export patch offset is not 28".to_owned());
    }
    Ok(())
}

fn validate_draw_root_layout(vs: &NativeStage, ps: &NativeStage) -> Result<(), String> {
    for (label, stage) in [("VS", vs), ("PS", ps)] {
        if stage.root_params.len() != 1 {
            return Err(format!(
                "{label} has {} root parameters, expected the verified single draw-table row",
                stage.root_params.len()
            ));
        }
        let param = stage.root_params[0];
        if param.root_type != 3
            || param.table_offset_dwords != 0
            || param.user_sgprs != 1
            || param.base_register != 27
            || param.user_data_dword != SMEM_TABLE_BASE_SGPR as u8
            || param.root_slot != 0
        {
            return Err(format!(
                "{label} root parameter is not the verified descriptor-table row at base 27"
            ));
        }
    }
    if !vs.used_resources.is_empty() {
        return Err("draw VS must not name a used constant-buffer resource".to_owned());
    }
    if ps.used_resources.len() != 1 {
        return Err(format!(
            "draw PS names {} used resources, expected one CBV",
            ps.used_resources.len()
        ));
    }
    let resource = ps.used_resources[0];
    if resource.resource_type != 2
        || resource.root_type != 3
        || resource.table_offset_dwords != 0
        || resource.lower_bound != 27
        || resource.stride != 0
        || resource.descriptor_dwords != 4
        || resource.user_data_dword != SMEM_TABLE_BASE_SGPR as u8
        || resource.root_slot != 0
    {
        return Err("draw PS used resource is not the verified CBV at table offset 0".to_owned());
    }
    Ok(())
}

fn validate_root_layout(
    stage: &NativeStage,
    table_offset_dwords: u32,
    table_slot: u32,
) -> Result<(), String> {
    let label = stage.stage.label();
    if stage.root_params.len() != 2 {
        return Err(format!(
            "{label} has {} root parameters, expected the verified two-row table layout",
            stage.root_params.len()
        ));
    }
    let expected = [
        (0_u32, 0_u32),
        (8_u32, 1_u32),
    ];
    for (index, (offset, base_register)) in expected.into_iter().enumerate() {
        let param = stage.root_params[index];
        if param.root_type != 3
            || param.table_offset_dwords != offset
            || param.user_sgprs != 1
            || param.base_register != base_register
            || param.user_data_dword != SMEM_TABLE_BASE_SGPR as u8
            || param.root_slot != 0
        {
            return Err(format!(
                "{label} root parameter {index} is not the verified descriptor-table row at offset {offset}"
            ));
        }
    }
    if stage.root_params[0].table_offset_dwords != 0 || stage.root_params[1].table_offset_dwords != 8 {
        return Err(format!(
            "{label} root parameter rows are not at table offsets 0 and 8"
        ));
    }
    if stage.used_resources.len() != 1 {
        return Err(format!(
            "{label} names {} used resources, expected the one CBV",
            stage.used_resources.len()
        ));
    }
    let resource = stage.used_resources[0];
    if resource.resource_type != 2
        || resource.root_type != 3
        || resource.table_offset_dwords != table_offset_dwords
        || resource.lower_bound != table_slot
        || resource.descriptor_dwords != 4
        || resource.user_data_dword != SMEM_TABLE_BASE_SGPR as u8
        || resource.root_slot != 0
    {
        return Err(format!(
            "{label} used resource is not the verified CBV descriptor at table offset {table_offset_dwords}"
        ));
    }
    Ok(())
}

fn validate_ps_stage_data(stage: &NativeStage) -> Result<(), String> {
    if stage.inputs != 0 || stage.export_patches != 1 {
        return Err(format!(
            "PS counts inputs={} export_patches={} are not the lowered constant-colour pair",
            stage.inputs, stage.export_patches
        ));
    }
    if stage.stage_data.len() < PS_STAGE_BYTES {
        return Err("PS stage data is truncated".to_owned());
    }
    if u32_at(&stage.stage_data, PS_INPUT_COUNT)? != 0 {
        return Err("PS stage data carries unexpected inputs".to_owned());
    }
    if u32_at(&stage.stage_data, PS_PATCH_SIZE)? != 6 {
        return Err("PS export patch size is not the verified six-dword size".to_owned());
    }
    Ok(())
}

/// Replaces the MRT0 export sequence with the compiler's full 32-bit RGBA variant.
fn patch_pixel_code(stage: &NativeStage) -> Result<Vec<u32>, String> {
    let size = u32_at(&stage.stage_data, PS_PATCH_SIZE)? as usize;
    if size != 6 {
        return Err(format!("PS export patch size {size} is not six dwords"));
    }
    let mut code = stage.code.clone();
    for mrt in 0..MRT_COUNT {
        let slot = PS_PATCHES + mrt * PATCH_BYTES;
        let offset = u32_at(&stage.stage_data, slot)?;
        if mrt == 0 {
            if offset as usize + size > code.len() {
                return Err("PS MRT0 export patch lies outside the shader code".to_owned());
            }
            let variant = slot + 4 + PATCH_FULL * PATCH_SLOT_DWORDS * 4;
            for index in 0..size {
                code[offset as usize + index] = u32_at(&stage.stage_data, variant + index * 4)?;
            }
        } else if offset != u32::MAX {
            return Err(format!(
                "PS export patch {mrt} is present, but lowering supports MRT0 only"
            ));
        }
    }
    Ok(code)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StageRole {
    Vertex,
    Pixel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scalar {
    Unknown,
    TableBase,
    Zero,
    Descriptor { slot: u32 },
    Cbv { slot: u32, index: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputSeeding {
    None,
    ConstantPair,
    VertexAttributes,
}

struct StageTranslation {
    statements: Vec<String>,
    tables: std::collections::BTreeMap<u32, u32>,
    position: Option<[String; 4]>,
    vs_export_color: Option<[String; 4]>,
    mrt0: Option<[String; 4]>,
    vertex_fetches: u32,
    temps: u32,
}

impl StageTranslation {
    fn temp(&mut self, expression: &str) -> String {
        let name = format!("t{}", self.temps);
        self.temps += 1;
        self.statements.push(format!("    float {name} = {expression};"));
        name
    }
}

fn translate_stage(
    stage: &NativeStage,
    code: &[u32],
    role: StageRole,
    seeding: InputSeeding,
    ps_varying: bool,
) -> Result<StageTranslation, String> {
    let mut out = StageTranslation {
        statements: Vec::new(),
        tables: std::collections::BTreeMap::new(),
        position: None,
        vs_export_color: None,
        mrt0: None,
        vertex_fetches: 0,
        temps: 0,
    };
    let mut scalars = [Scalar::Unknown; 128];
    scalars[8] = Scalar::TableBase;
    scalars[9] = Scalar::Zero;
    let mut vregs: Vec<Option<String>> = vec![None; 256];
    let mut pending_interpolants: std::collections::BTreeSet<(usize, usize)> =
        std::collections::BTreeSet::new();
    match seeding {
        InputSeeding::None => {}
        InputSeeding::ConstantPair => {
            vregs[4] = Some("input0.x".to_owned());
            vregs[5] = Some("input0.y".to_owned());
        }
        InputSeeding::VertexAttributes => {
            vregs[4] = Some("input_position.x".to_owned());
            vregs[5] = Some("input_position.y".to_owned());
            vregs[6] = Some("input_position.z".to_owned());
            vregs[8] = Some("input_color.x".to_owned());
            vregs[9] = Some("input_color.y".to_owned());
            vregs[10] = Some("input_color.z".to_owned());
            vregs[11] = Some("input_color.w".to_owned());
            vregs[12] = Some("input_texcoord.x".to_owned());
            vregs[13] = Some("input_texcoord.y".to_owned());
        }
    }
    let mut offset = 0usize;
    let mut ended = false;
    while offset < code.len() {
        let word = code[offset];
        if ended {
            if word != OP_S_CODE_END {
                return Err(format!(
                    "{}: word {offset} 0x{word:08x} follows s_endpgm and is not s_code_end",
                    stage.stage.label()
                ));
            }
            offset += 1;
            continue;
        }
        let top26 = word >> 26;
        let top25 = word >> 25;
        let mut length = 1usize;
        match top26 {
            0x35 => {
                // VOP3: two words, plus one literal word when a source field is the literal code.
                let op = (word >> 16) & 0x3ff;
                let literal = offset + 1 < code.len()
                    && ((0..3).any(|field| ((code[offset + 1] >> (9 * field)) & 0x1ff) == 0xff));
                length = 2 + usize::from(literal);
                if offset + length > code.len() {
                    return Err(format!(
                        "{}: truncated VOP3 at word {offset}",
                        stage.stage.label()
                    ));
                }
                let w1 = code[offset + 1];
                if op == 0x180 {
                    // v_nop: the compiler carries a shader hash in the operand fields.
                } else if op == 0x14b {
                    // v_fma_f32 vdst, src0, src1, src2
                    if word & 0xff00 != 0 || w1 >> 27 != 0 {
                        return Err(format!(
                            "{}: VOP3 fma modifiers at word {offset} are not lowered",
                            stage.stage.label()
                        ));
                    }
                    let dst = (word & 0xff) as usize;
                    let src0 = scalar_operand(
                        (w1 & 0x1ff) as u32,
                        &scalars,
                        &vregs,
                        stage.stage.label(),
                        offset,
                    )?;
                    let src1 = scalar_operand(
                        ((w1 >> 9) & 0x1ff) as u32,
                        &scalars,
                        &vregs,
                        stage.stage.label(),
                        offset,
                    )?;
                    let src2 = scalar_operand(
                        ((w1 >> 18) & 0x1ff) as u32,
                        &scalars,
                        &vregs,
                        stage.stage.label(),
                        offset,
                    )?;
                    let temp = out.temp(&format!("fma({src0}, {src1}, {src2})"));
                    vregs[dst] = Some(temp);
                } else {
                    return Err(format!(
                        "{}: unsupported VOP3 opcode 0x{op:x} at word {offset}",
                        stage.stage.label()
                    ));
                }
            }
            _ if top25 == 0x3f => {
                // VOP1
                if word & 0x1ff == 0xff {
                    return Err(format!(
                        "{}: unsupported VOP1 encoding 0x{word:08x} at word {offset}",
                        stage.stage.label()
                    ));
                }
                let op = (word >> 9) & 0xff;
                if op != 0x01 {
                    return Err(format!(
                        "{}: unsupported VOP1 opcode 0x{op:x} at word {offset}",
                        stage.stage.label()
                    ));
                }
                let dst = ((word >> 17) & 0xff) as usize;
                let expr = scalar_operand(
                    word & 0x1ff,
                    &scalars,
                    &vregs,
                    stage.stage.label(),
                    offset,
                )?;
                let temp = out.temp(&expr);
                vregs[dst] = Some(temp);
            }
            _ if top25 == 0x2b || top25 == 0x07 => {
                // VOP2: v_fmac_f32 accumulates into vdst; v_mul_legacy_f32 multiplies.
                let dst = ((word >> 17) & 0xff) as usize;
                let src0 = scalar_operand(
                    word & 0x1ff,
                    &scalars,
                    &vregs,
                    stage.stage.label(),
                    offset,
                )?;
                let src1_index = ((word >> 9) & 0xff) as usize;
                let src1 = vreg_expr(&vregs, src1_index, stage.stage.label(), offset)?;
                let expression = if top25 == 0x2b {
                    let accumulated = vreg_expr(&vregs, dst, stage.stage.label(), offset)?;
                    format!("fma({src0}, {src1}, {accumulated})")
                } else {
                    format!("{src0} * {src1}")
                };
                let temp = out.temp(&expression);
                vregs[dst] = Some(temp);
            }
            0x32 => {
                // VINTRP: interpolate the single COLOR0 varying for the draw PS.
                let op = (word >> 16) & 3;
                let vdst = ((word >> 18) & 0xff) as usize;
                let attr = (word >> 10) & 0x3f;
                let chan = ((word >> 8) & 3) as usize;
                let vsrc = word & 0xff;
                if !ps_varying || attr != 0 {
                    return Err(format!(
                        "{}: VINTRP at word {offset} is not the verified PS varying interpolation",
                        stage.stage.label()
                    ));
                }
                match op {
                    0 => {
                        if vsrc != 0 || !pending_interpolants.insert((vdst, chan)) {
                            return Err(format!(
                                "{}: VINTRP P1 at word {offset} is not a fresh v0 interpolation",
                                stage.stage.label()
                            ));
                        }
                    }
                    1 => {
                        if vsrc != 1 || !pending_interpolants.remove(&(vdst, chan)) {
                            return Err(format!(
                                "{}: VINTRP P2 at word {offset} has no matching P1",
                                stage.stage.label()
                            ));
                        }
                        vregs[vdst] = Some(format!(
                            "elvora_varying.{}",
                            ["x", "y", "z", "w"][chan]
                        ));
                    }
                    _ => {
                        return Err(format!(
                            "{}: unsupported VINTRP opcode {op} at word {offset}",
                            stage.stage.label()
                        ))
                    }
                }
            }
            0x3d => {
                // SMEM: s_load_dwordx4 or s_buffer_load_dwordx4/x8.
                if offset + 1 >= code.len() {
                    return Err(format!(
                        "{}: truncated SMEM at word {offset}",
                        stage.stage.label()
                    ));
                }
                let w1 = code[offset + 1];
                length = 2;
                let op = (word >> 18) & 0xff;
                let sdata = ((word >> 6) & 0x7f) as usize;
                let sbase = (word & 0x3f) as usize;
                let soffset = (w1 >> 25) & 0x7f;
                let immediate = w1 & 0x1f_ffff;
                let label = stage.stage.label();
                match op {
                    0x02 => {
                        // s_load_dwordx4: load one CBV hardware descriptor from the table.
                        let expected_sdata =
                            if role == StageRole::Pixel && ps_varying { 4 } else { 0 };
                        if sdata != expected_sdata
                            || sbase * 2 != SMEM_TABLE_BASE_SGPR as usize
                            || soffset != 125
                            || immediate & 3 != 0
                        {
                            return Err(format!(
                                "{label}: SMEM table load at word {offset} is not the verified descriptor-table form"
                            ));
                        }
                        if scalars[(sbase * 2 + 1) as usize] != Scalar::Zero {
                            return Err(format!(
                                "{label}: SMEM table load at word {offset} uses an uninitialised high base SGPR"
                            ));
                        }
                        let table_dwords = immediate / 4;
                        let slot = table_slot_for_offset(stage, table_dwords).ok_or_else(|| {
                            format!(
                                "{label}: SMEM table offset {immediate} bytes does not name a used CBV"
                            )
                        })?;
                        for entry in &mut scalars[sdata..sdata + 4] {
                            *entry = Scalar::Descriptor { slot };
                        }
                    }
                    0x0a | 0x0b => {
                        let count = if op == 0x0a { 4 } else { 8 };
                        let base = sbase * 2;
                        if sdata != SMEM_DATA_SGPR as usize
                            || soffset != 125
                            || immediate & 3 != 0
                            || base + 4 > scalars.len()
                        {
                            return Err(format!(
                                "{label}: s_buffer_load at word {offset} is not the verified descriptor, null, aligned-offset form"
                            ));
                        }
                        let slot = match scalars[base] {
                            Scalar::Descriptor { slot } => slot,
                            _ => {
                                return Err(format!(
                                    "{label}: s_buffer_load at word {offset} has no table descriptor base"
                                ))
                            }
                        };
                        if !scalars[base..base + 4]
                            .iter()
                            .all(|entry| matches!(entry, Scalar::Descriptor { slot: s } if *s == slot))
                        {
                            return Err(format!(
                                "{label}: s_buffer_load at word {offset} uses a mixed descriptor base"
                            ));
                        }
                        let first = (immediate / 4) as u32;
                        for index in 0..count {
                            scalars[sdata + index] = Scalar::Cbv {
                                slot,
                                index: first + index as u32,
                            };
                        }
                        let entry = out.tables.entry(slot).or_insert(0);
                        *entry = (*entry).max(first + count as u32);
                    }
                    _ => {
                        return Err(format!(
                            "{label}: unsupported SMEM opcode 0x{op:x} at word {offset}"
                        ))
                    }
                }
            }
            0x3e => {
                // EXP
                if offset + 1 >= code.len() {
                    return Err(format!(
                        "{}: truncated EXP at word {offset}",
                        stage.stage.label()
                    ));
                }
                let w1 = code[offset + 1];
                length = 2;
                let en = word & 0xf;
                let target = (word >> 4) & 0x3f;
                let compressed = (word >> 10) & 1;
                if en != 0xf || compressed != 0 {
                    return Err(format!(
                        "{}: EXP at word {offset} is not a full four-component uncompressed export",
                        stage.stage.label()
                    ));
                }
                let mut components = Vec::with_capacity(4);
                for index in 0..4 {
                    let vgpr = ((w1 >> (8 * index)) & 0xff) as usize;
                    components.push(vreg_expr(
                        &vregs,
                        vgpr,
                        stage.stage.label(),
                        offset,
                    )?);
                }
                let components: [String; 4] = components.try_into().expect("four components");
                match role {
                    StageRole::Vertex => match target {
                        12 => out.position = Some(components),
                        32 => out.vs_export_color = Some(components),
                        33 => {}
                        other => {
                            return Err(format!(
                                "VS: unsupported EXP target {other} at word {offset}"
                            ))
                        }
                    },
                    StageRole::Pixel => {
                        if target != 0 {
                            return Err(format!(
                                "PS: unsupported EXP target {target} at word {offset}"
                            ));
                        }
                        if out.mrt0.is_some() {
                            return Err("PS exports mrt0 more than once".to_owned());
                        }
                        out.mrt0 = Some(components);
                    }
                }
            }
            _ if (word >> 23) == 0x17d => {
                // SOP1
                let op = (word >> 8) & 0xff;
                let sdst = ((word >> 16) & 0x7f) as usize;
                let src0 = word & 0xff;
                match op {
                    0x21 => {
                        // s_swappc_b64 s[4:5], s[4:5]: vertex-fetch call marker.
                        if sdst != 4 || src0 != 4 || role != StageRole::Vertex {
                            return Err(format!(
                                "{}: s_swappc at word {offset} is not the VS vertex-fetch call",
                                stage.stage.label()
                            ));
                        }
                        out.vertex_fetches += 1;
                    }
                    0x03 => match (sdst, src0) {
                        // s_mov_b32 s9, 0
                        (9, 128) => scalars[9] = Scalar::Zero,
                        // s_mov_b32 s2, s9 (save the zero high half of the table base)
                        (2, 9) => scalars[2] = scalars[9],
                        // s_mov_b32 m0, s2 (M0 receives that zero high half)
                        (124, 2) => {
                            if scalars[2] != Scalar::Zero {
                                return Err(format!(
                                    "{}: s_mov to m0 at word {offset} is not zero",
                                    stage.stage.label()
                                ));
                            }
                        }
                        _ => {
                            return Err(format!(
                                "{}: s_mov at word {offset} is not one of the verified scalar moves",
                                stage.stage.label()
                            ))
                        }
                    },
                    _ => {
                        return Err(format!(
                            "{}: unsupported SOP1 opcode 0x{op:x} at word {offset}",
                            stage.stage.label()
                        ))
                    }
                }
            }
            _ if (word >> 23) == 0x17f => {
                let op = (word >> 16) & 0x7f;
                match op {
                    0x00 => {} // s_nop
                    0x0c => {} // s_waitcnt, ordering is modeled sequentially below
                    0x20 => {} // s_inst_prefetch
                    0x01 => {
                        if word != OP_S_ENDPGM {
                            return Err(format!(
                                "{}: unsupported s_endpgm form 0x{word:08x}",
                                stage.stage.label()
                            ));
                        }
                        ended = true;
                    }
                    0x1f => {
                        return Err(format!(
                            "{}: s_code_end at word {offset} precedes s_endpgm",
                            stage.stage.label()
                        ))
                    }
                    _ => {
                        return Err(format!(
                            "{}: unsupported SOPP opcode 0x{op:x} at word {offset}",
                            stage.stage.label()
                        ))
                    }
                }
            }
            _ => {
                return Err(format!(
                    "{}: unsupported instruction 0x{word:08x} at word {offset}",
                    stage.stage.label()
                ))
            }
        }
        offset += length;
    }
    if !ended {
        return Err(format!(
            "{}: instruction stream has no s_endpgm",
            stage.stage.label()
        ));
    }
    if !pending_interpolants.is_empty() {
        return Err(format!(
            "{}: VINTRP sequences are incomplete",
            stage.stage.label()
        ));
    }
    Ok(out)
}

fn table_slot_for_offset(stage: &NativeStage, table_dwords: u32) -> Option<u32> {
    stage
        .used_resources
        .iter()
        .find(|resource| {
            resource.resource_type == 2
                && resource.root_type == 3
                && resource.descriptor_dwords == 4
                && resource.table_offset_dwords == table_dwords
        })
        .map(|resource| resource.table_offset_dwords / 8)
}

fn scalar_operand(
    code: u32,
    scalars: &[Scalar; 128],
    vregs: &[Option<String>],
    label: &str,
    offset: usize,
) -> Result<String, String> {
    match code {
        0..=127 => match &scalars[code as usize] {
            Scalar::Cbv { slot, index } => Ok(format!("as_type<float>(c{slot}.d[{index}])")),
            _ => Err(format!(
                "{label}: operand s{code} at word {offset} is not a loaded CBV dword"
            )),
        },
        128..=255 => inline_constant(code)
            .map(|value| format!("{value:?}f"))
            .ok_or_else(|| {
                format!("{label}: inline constant {code} at word {offset} is not lowered")
            }),
        256..=511 => vreg_expr(vregs, (code - 256) as usize, label, offset),
        _ => Err(format!(
            "{label}: operand code 0x{code:x} at word {offset} is not lowered"
        )),
    }
}

fn inline_constant(code: u32) -> Option<f32> {
    match code {
        INLINE_ZERO => Some(0.0),
        INLINE_ONE => Some(1.0),
        _ => None,
    }
}

fn vreg_expr(
    vregs: &[Option<String>],
    index: usize,
    label: &str,
    offset: usize,
) -> Result<String, String> {
    vregs
        .get(index)
        .and_then(|value| value.clone())
        .ok_or_else(|| format!("{label}: VGPR v{index} at word {offset} has no defined value"))
}

fn assemble_msl(
    vs: &StageTranslation,
    ps: &StageTranslation,
    vs_slot: u32,
    vs_dwords: u32,
    ps_slot: u32,
    ps_dwords: u32,
    input_offset: u32,
) -> String {
    let position = vs.position.as_ref().expect("position export");
    let color = ps.mrt0.as_ref().expect("mrt0 export");
    let mut source = String::new();
    source.push_str(
        "#include <metal_stdlib>\nusing namespace metal;\n\n\
         struct ElvoraDrawParams {\n    uint stride_floats;\n};\n\n",
    );
    for (slot, dwords) in [
        (vs_slot, vs_dwords),
        (ps_slot, ps_dwords),
    ] {
        source.push_str(&format!(
            "struct ElvoraConstants{slot} {{\n    uint d[{dwords}];\n}};\n\n"
        ));
    }
    source.push_str("struct ElvoraVertexOut {\n    float4 position [[position]];\n};\n\n");
    source.push_str(&format!(
        "vertex ElvoraVertexOut {VERTEX_ENTRY}(\n    uint vertex_id [[vertex_id]],\n    constant ElvoraConstants{vs_slot}& c{vs_slot} [[buffer({vs_slot})]],\n    const device float* vertices [[buffer(1)]],\n    constant ElvoraDrawParams& params [[buffer(2)]]\n) {{\n    uint base = vertex_id * params.stride_floats + {}u;\n    float2 input0 = float2(vertices[base], vertices[base + 1u]);\n",
        input_offset / 4
    ));
    for line in &vs.statements {
        source.push_str(line);
        source.push('\n');
    }
    source.push_str(&format!(
        "    ElvoraVertexOut out;\n    out.position = float4({}, {}, {}, {});\n    return out;\n}}\n\n",
        position[0], position[1], position[2], position[3]
    ));
    source.push_str(&format!(
        "fragment float4 {FRAGMENT_ENTRY}(\n    constant ElvoraConstants{ps_slot}& c{ps_slot} [[buffer({ps_slot})]]\n) {{\n"
    ));
    for line in &ps.statements {
        source.push_str(line);
        source.push('\n');
    }
    source.push_str(&format!(
        "    return float4({}, {}, {}, {});\n}}\n",
        color[0], color[1], color[2], color[3]
    ));
    source
}

fn assemble_draw_msl(
    vs: &StageTranslation,
    ps: &StageTranslation,
    ps_slot: u32,
    ps_dwords: u32,
) -> String {
    let position = vs.position.as_ref().expect("position export");
    let varying = vs.vs_export_color.as_ref().expect("COLOR0 export");
    let color = ps.mrt0.as_ref().expect("mrt0 export");
    let mut source = String::new();
    source.push_str(
        "#include <metal_stdlib>\nusing namespace metal;\n\n\
         struct ElvoraDrawParams {\n    uint stride_floats;\n};\n\n",
    );
    source.push_str(&format!(
        "struct ElvoraConstants{ps_slot} {{\n    uint d[{ps_dwords}];\n}};\n\n"
    ));
    source.push_str(
        "struct ElvoraVertexOut {\n    float4 position [[position]];\n    float4 elvora_varying;\n};\n\n",
    );
    source.push_str(&format!(
        "vertex ElvoraVertexOut {VERTEX_ENTRY}(\n    uint vertex_id [[vertex_id]],\n    const device float* vertices [[buffer(1)]],\n    constant ElvoraDrawParams& params [[buffer(2)]]\n) {{\n    uint base = vertex_id * params.stride_floats;\n    const device float* vertex_ptr = vertices + base;\n    const device uchar* vertex_bytes = reinterpret_cast<const device uchar*>(vertex_ptr);\n    float3 input_position = float3(vertex_ptr[0], vertex_ptr[1], vertex_ptr[2]);\n    float4 input_color = float4(float(vertex_bytes[12]), float(vertex_bytes[13]), float(vertex_bytes[14]), float(vertex_bytes[15])) / 255.0f;\n    float2 input_texcoord = float2(vertex_ptr[4], vertex_ptr[5]);\n"
    ));
    for line in &vs.statements {
        source.push_str(line);
        source.push('\n');
    }
    source.push_str(&format!(
        "    ElvoraVertexOut out;\n    out.position = float4({}, {}, {}, {});\n    out.elvora_varying = float4({}, {}, {}, {});\n    return out;\n}}\n\n",
        position[0], position[1], position[2], position[3],
        varying[0], varying[1], varying[2], varying[3]
    ));
    source.push_str(&format!(
        "fragment float4 {FRAGMENT_ENTRY}(\n    ElvoraVertexOut in [[stage_in]],\n    constant ElvoraConstants{ps_slot}& c{ps_slot} [[buffer({ps_slot})]]\n) {{\n    float4 elvora_varying = in.elvora_varying;\n"
    ));
    for line in &ps.statements {
        source.push_str(line);
        source.push('\n');
    }
    source.push_str(&format!(
        "    return float4({}, {}, {}, {});\n}}\n",
        color[0], color[1], color[2], color[3]
    ));
    source
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32, String> {
    bytes
        .get(at..at + 4)
        .map(|slice| u32::from_le_bytes(slice.try_into().expect("four bytes")))
        .ok_or_else(|| "stage data is out of bounds".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_shader::{NativeRootParam, NativeStage, NativeUsedResource};

    const VS_CODE: [u32; 64] = [
        0xd580_c59e, 0x03ff_abc0, 0xa686_db39, 0xd580_c11c, 0x03fe_5b2a, 0xc4d8_0803,
        0xbe84_2104, 0xbfa0_0003, 0xbe89_0380, 0x7e06_02f2, 0xf408_0004, 0xfa00_0000,
        0x7e00_0280, 0xbf8c_c07f, 0xf42c_0000, 0xfa00_0000, 0xbf8c_0070, 0xd54b_0001,
        0x000e_0a01, 0xd54b_0002, 0x001e_0a05, 0x5602_0800, 0x5604_0804, 0xf800_08cf,
        0x0303_0201, 0xf800_020f, 0x0300_0000, 0xbf81_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
    ];

    const PS_CODE: [u32; 64] = [
        0xd580_ac0f, 0x03fe_c334, 0xc890_fb86, 0xd580_bc31, 0x03fe_135b, 0xfe35_2a58,
        0xbfa0_0003, 0xbe89_0380, 0xf408_0004, 0xfa00_0020, 0xbf8c_c07f, 0xf428_0000,
        0xfa00_0000, 0xbf8c_c07f, 0x7e04_0200, 0x7e06_0201, 0x7e08_0202, 0x7e0a_0203,
        0xbf80_0000, 0xbf80_0000, 0x5e00_0702, 0x5e02_0b04, 0xf800_1c0f, 0x0000_0100,
        0xbf81_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
    ];

    fn root_params() -> Vec<NativeRootParam> {
        vec![
            NativeRootParam {
                root_type: 3,
                table_offset_dwords: 0,
                user_sgprs: 1,
                base_register: 0,
                user_data_dword: 8,
                root_slot: 0,
            },
            NativeRootParam {
                root_type: 3,
                table_offset_dwords: 8,
                user_sgprs: 1,
                base_register: 1,
                user_data_dword: 8,
                root_slot: 0,
            },
        ]
    }

    fn used_cbv(table_dwords: u32, slot: u32) -> NativeUsedResource {
        NativeUsedResource {
            resource_type: 2,
            root_type: 3,
            table_offset_dwords: table_dwords,
            lower_bound: slot,
            stride: 0,
            descriptor_dwords: 4,
            user_data_dword: 8,
            root_slot: 0,
        }
    }

    fn test_stage_data(stage: NativeStageKind, with_patch: bool) -> Vec<u8> {
        let mut data = vec![0_u8; if with_patch { PS_STAGE_BYTES } else { 0x18c }];
        if stage == NativeStageKind::Vs {
            data[VS_INPUT_BYTES..VS_INPUT_BYTES + 5].copy_from_slice(&[6, 0, 3, 4, 1]);
            data[0xc4..0xc8].copy_from_slice(&1_u32.to_le_bytes());
        } else {
            data[PS_PATCH_SIZE..PS_PATCH_SIZE + 4].copy_from_slice(&6_u32.to_le_bytes());
            data[PS_PATCHES..PS_PATCHES + 4].copy_from_slice(&18_u32.to_le_bytes());
            for mrt in 1..MRT_COUNT {
                let at = PS_PATCHES + mrt * PATCH_BYTES;
                data[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
            }
            let variant = PS_PATCHES + 4 + PATCH_FULL * PATCH_SLOT_DWORDS * 4;
            let words: [u32; 6] = [
                0xbf80_0000, 0xbf80_0000, 0xbf80_0000, 0xbf80_0000, 0xf800_180f, 0x0504_0302,
            ];
            for (index, word) in words.iter().enumerate() {
                let at = variant + index * 4;
                data[at..at + 4].copy_from_slice(&word.to_le_bytes());
            }
        }
        data
    }

    fn target_program() -> NativeProgram {
        let vs = NativeStage {
            stage: NativeStageKind::Vs,
            code: VS_CODE.to_vec(),
            endpgm_word: Some(27),
            wave32: false,
            vgprs: 8,
            sgprs: 12,
            lds_bytes: 0,
            root_params: root_params(),
            used_resources: vec![used_cbv(0, 0)],
            inputs: 1,
            outputs: 0,
            export_patches: 0,
            stage_data: test_stage_data(NativeStageKind::Vs, false),
        };
        let ps = NativeStage {
            stage: NativeStageKind::Ps,
            code: PS_CODE.to_vec(),
            endpgm_word: Some(24),
            wave32: false,
            vgprs: 8,
            sgprs: 12,
            lds_bytes: 0,
            root_params: root_params(),
            used_resources: vec![used_cbv(8, 1)],
            inputs: 0,
            outputs: 0,
            export_patches: 1,
            stage_data: test_stage_data(NativeStageKind::Ps, true),
        };
        NativeProgram::from_stages(vec![vs, ps])
    }

    fn target_layout() -> Vec<InputLayoutElement> {
        vec![InputLayoutElement {
            semantic_name: "POSITION".to_owned(),
            semantic_index: 0,
            format: 16,
            input_slot: 0,
            aligned_offset: 0,
            slot_class: 0,
            step_rate: 0,
        }]
    }

    #[test]
    fn lowers_the_captured_pair_to_bound_msl() {
        let lowered = lower_native_program(&target_program(), &target_layout()).expect("lowered");
        assert_eq!(lowered.vs_table_slot, 0);
        assert_eq!(lowered.vs_constant_bytes, 32);
        assert_eq!(lowered.ps_table_slot, 1);
        assert_eq!(lowered.ps_constant_bytes, 16);
        assert_eq!(lowered.vs_input_offset, 0);
        assert!(lowered.source.contains(
            "fma(as_type<float>(c0.d[1]), input0.y, as_type<float>(c0.d[3]))"
        ));
        assert!(lowered
            .source
            .contains("fma(as_type<float>(c0.d[0]), input0.x, t2)"));
        assert!(lowered
            .source
            .contains("out.position = float4(t4, t5, t0, t0);"));
        assert!(lowered
            .source
            .contains("fma(as_type<float>(c0.d[4]), input0.x, t3)"));
        assert!(lowered.source.contains("return float4("));
        assert!(lowered.source.contains("c1.d[0]"));
    }

    #[test]
    fn lowering_uses_the_patched_full_rgba_export() {
        let lowered = lower_native_program(&target_program(), &target_layout()).expect("lowered");
        let fragment = lowered
            .source
            .split("fragment float4")
            .nth(1)
            .expect("fragment stage");
        assert!(fragment.contains("return float4(t0, t1, t2, t3);"));
        assert!(!lowered.source.contains("v_cvt_pkrtz"));
        assert!(!lowered.source.contains("f8001c0f"));
    }

    #[test]
    fn lowering_rejects_a_different_stage_shape() {
        let mut program = target_program();
        program.stages[0].inputs = 2;
        let error = lower_native_program(&program, &target_layout()).expect_err("refused");
        assert!(error.contains("single-input"), "{error}");
    }

    #[test]
    fn lowering_rejects_an_unsupported_instruction() {
        let mut program = target_program();
        program.stages[0].code[7] = 0xbf8b_0000;
        let error = lower_native_program(&program, &target_layout()).expect_err("refused");
        assert!(error.contains("SOPP") || error.contains("unsupported"), "{error}");
    }

    #[test]
    fn lowered_msl_compiles_to_a_real_metal_pipeline() {
        let lowered = lower_native_program(&target_program(), &target_layout()).expect("lowered");
        let Ok(metal) = arcane_platform::gpu::MetalBackend::initialize_in_memory() else {
            eprintln!("skipping Metal compile test: this Mac has no Metal device");
            return;
        };
        metal
            .compile_guest_render_pipeline(
                &lowered.source,
                lowered.vertex_entry,
                lowered.fragment_entry,
                arcane_platform::gpu::MetalDrawBlend::default(),
            )
            .expect("Metal compiles the lowered pipeline");
    }

    #[test]
    fn lowering_rejects_a_mismatched_input_layout() {
        let mut layout = target_layout();
        layout[0].format = 34;
        let error = lower_native_program(&target_program(), &layout).expect_err("refused");
        assert!(error.contains("R32G32_FLOAT"), "{error}");
    }

    const DRAW_VS_CODE: [u32; 64] = [
        0xd580_3b90, 0x03fe_af71, 0x71f7_3522, 0xd580_3dcc, 0x03ff_b156, 0xb04e_ca2d,
        0xbe84_2104, 0xbfa0_0003, 0x7e0e_02f2, 0x7e04_0280, 0xbf8c_3f70, 0xf800_08cf,
        0x0706_0504, 0xf800_020f, 0x0b0a_0908, 0xf800_021f, 0x0702_0d0c, 0xbf81_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
    ];

    const DRAW_PS_CODE: [u32; 80] = [
        0xd580_e1b8, 0x03ff_f3f7, 0x219d_0ff9, 0xd580_ec98, 0x03ff_c7a2, 0x5a9b_9682,
        0xbfa0_0003, 0xbe82_0309, 0xbe89_0380, 0xbefc_0302, 0xf408_0104, 0xfa00_0000,
        0xc808_0000, 0xc80c_0100, 0xc810_0200, 0xc800_0300, 0xc809_0001, 0xc80d_0101,
        0xc811_0201, 0xc801_0301, 0xbf8c_c07f, 0xf428_0002, 0xfa00_0020, 0xbf8c_c07f,
        0x0e04_0400, 0x0e06_0601, 0x0e08_0802, 0x0e0a_0003, 0xbf80_0000, 0xbf80_0000,
        0x5e00_0702, 0x5e02_0b04, 0xf800_1c0f, 0x0000_0100, 0xbf81_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000, 0xbf9f_0000,
        0xbf9f_0000, 0xbf9f_0000,
    ];

    fn draw_stage_data(stage: NativeStageKind, with_patch: bool) -> Vec<u8> {
        let mut data = vec![0_u8; if with_patch { PS_STAGE_BYTES } else { 0x18c }];
        if stage == NativeStageKind::Vs {
            data[VS_INPUT_BYTES..VS_INPUT_BYTES + 15].copy_from_slice(&[
                6, 0, 7, 4, 2, 6, 1, 0x0f, 8, 3, 6, 2, 3, 12, 1,
            ]);
            data[0xc8..0xc8 + 12]
                .copy_from_slice(&[6, 1, 0, 0, 0, 0, 6, 2, 1, 0, 0, 0]);
            data[VS_OUTPUT_COUNT..VS_OUTPUT_COUNT + 4].copy_from_slice(&2_u32.to_le_bytes());
        } else {
            data[PS_INPUTS_AT..PS_INPUTS_AT + 8]
                .copy_from_slice(&[6, 1, 0x0f, 0, 0, 0, 1, 2]);
            data[PS_INPUT_COUNT..PS_INPUT_COUNT + 4].copy_from_slice(&1_u32.to_le_bytes());
            data[0x134..0x138].copy_from_slice(&2_u32.to_le_bytes());
            data[0x138..0x13c].copy_from_slice(&0x10_u32.to_le_bytes());
            data[PS_PATCH_SIZE..PS_PATCH_SIZE + 4].copy_from_slice(&6_u32.to_le_bytes());
            data[PS_PATCHES..PS_PATCHES + 4].copy_from_slice(&28_u32.to_le_bytes());
            for mrt in 1..MRT_COUNT {
                let at = PS_PATCHES + mrt * PATCH_BYTES;
                data[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
            }
            let variant = PS_PATCHES + 4 + PATCH_FULL * PATCH_SLOT_DWORDS * 4;
            let words: [u32; 6] = [
                0xbf80_0000, 0xbf80_0000, 0xbf80_0000, 0xbf80_0000, 0xf800_180f, 0x0504_0302,
            ];
            for (index, word) in words.iter().enumerate() {
                let at = variant + index * 4;
                data[at..at + 4].copy_from_slice(&word.to_le_bytes());
            }
        }
        data
    }

    fn draw_root_params() -> Vec<NativeRootParam> {
        vec![NativeRootParam {
            root_type: 3,
            table_offset_dwords: 0,
            user_sgprs: 1,
            base_register: 27,
            user_data_dword: 8,
            root_slot: 0,
        }]
    }

    fn draw_program() -> NativeProgram {
        let vs = NativeStage {
            stage: NativeStageKind::Vs,
            code: DRAW_VS_CODE.to_vec(),
            endpgm_word: Some(17),
            wave32: false,
            vgprs: 14,
            sgprs: 12,
            lds_bytes: 0,
            root_params: draw_root_params(),
            used_resources: Vec::new(),
            inputs: 3,
            outputs: 2,
            export_patches: 0,
            stage_data: draw_stage_data(NativeStageKind::Vs, false),
        };
        let ps = NativeStage {
            stage: NativeStageKind::Ps,
            code: DRAW_PS_CODE.to_vec(),
            endpgm_word: Some(34),
            wave32: false,
            vgprs: 8,
            sgprs: 12,
            lds_bytes: 0,
            root_params: draw_root_params(),
            used_resources: vec![used_cbv(0, 27)],
            inputs: 1,
            outputs: 0,
            export_patches: 1,
            stage_data: draw_stage_data(NativeStageKind::Ps, true),
        };
        NativeProgram::from_stages(vec![vs, ps])
    }

    fn draw_layout() -> Vec<InputLayoutElement> {
        vec![
            InputLayoutElement {
                semantic_name: "POSITION".to_owned(),
                semantic_index: 0,
                format: 6,
                input_slot: 0,
                aligned_offset: 0,
                slot_class: 0,
                step_rate: 0,
            },
            InputLayoutElement {
                semantic_name: "COLOR".to_owned(),
                semantic_index: 0,
                format: 28,
                input_slot: 0,
                aligned_offset: 12,
                slot_class: 0,
                step_rate: 0,
            },
            InputLayoutElement {
                semantic_name: "TEXCOORD".to_owned(),
                semantic_index: 0,
                format: 16,
                input_slot: 0,
                aligned_offset: 16,
                slot_class: 0,
                step_rate: 0,
            },
        ]
    }

    #[test]
    fn lowers_the_captured_draw_pair_to_bound_msl() {
        let lowered = lower_native_program(&draw_program(), &draw_layout()).expect("lowered");
        assert_eq!(lowered.vs_table_slot, 0);
        assert_eq!(lowered.vs_constant_bytes, 0);
        assert_eq!(lowered.ps_table_slot, 0);
        assert_eq!(lowered.ps_constant_bytes, 48);
        assert_eq!(lowered.vs_input_offset, 0);
        assert_eq!(lowered.vs_input_format, 6);
        assert_eq!(lowered.vs_input_end, 24);
        assert!(lowered.source.contains("uint d[12];"));
        assert!(lowered.source.contains("vertex_id * params.stride_floats"));
        assert!(lowered
            .source
            .contains("as_type<float>(c0.d[8]) * elvora_varying.x"));
        assert!(lowered.source.contains("as_type<float>(c0.d[11]) * elvora_varying.w"));
        assert!(lowered
            .source
            .contains("out.position = float4(input_position.x, input_position.y, input_position.z, t0);"));
        assert!(lowered.source.contains("elvora_varying = float4("));
        assert!(lowered.source.contains("return float4("));
    }

    #[test]
    fn lowered_draw_msl_compiles_to_a_real_metal_pipeline() {
        let lowered = lower_native_program(&draw_program(), &draw_layout()).expect("lowered");
        let Ok(metal) = arcane_platform::gpu::MetalBackend::initialize_in_memory() else {
            eprintln!("skipping Metal compile test: this Mac has no Metal device");
            return;
        };
        metal
            .compile_guest_render_pipeline(
                &lowered.source,
                lowered.vertex_entry,
                lowered.fragment_entry,
                arcane_platform::gpu::MetalDrawBlend::default(),
            )
            .expect("Metal compiles the lowered draw pipeline");
    }
}
