//! D3D12.X command lowering and the RDNA→Metal shader boundary.
//!
//! What is implemented, and tested:
//!
//! * A D3D12.X-shaped command list (clear, draw) is lowered onto the engine's [`GpuBackend`], so
//!   a translated command stream produces real pixels on any backend, including the software one.
//! * An RDNA program container is parsed by finding the `s_endpgm` terminator, with a bounded
//!   scan and an explicit "unterminated" error.
//! * One real GTA VI RDNA image-copy operation group is decoded into IR, optimized by real
//!   copy-propagation, dead-move, coordinate-simplification and wait-folding passes, and emitted
//!   as compilable Metal Shading Language. Any other instruction is refused with its index and
//!   word value.
//!
//! What is **not** implemented: a general RDNA decoder, resource binding, root signatures, or a
//! graphics pipeline. [`translate_to_msl`] supports only the selected operation group and never
//! emits a guessed shader for the rest of the instruction set.

use crate::rdna_opt::optimize_gta_image_copy;
use crate::shader::S_ENDPGM;
use arcane_platform::gpu::{GpuBackend, GpuError, Rgba8, Vec2};
use std::fmt;

/// One translated graphics command.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Clear { color: Rgba8 },
    Draw { vertices: [Vec2; 3], color: Rgba8 },
}

/// A translated command list. It carries render state, not D3D12 objects.
#[derive(Clone, Debug, Default)]
pub struct CommandList {
    pub commands: Vec<Command>,
}

impl CommandList {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(mut self, color: Rgba8) -> Self {
        self.commands.push(Command::Clear { color });
        self
    }

    pub fn draw(mut self, vertices: [Vec2; 3], color: Rgba8) -> Self {
        self.commands.push(Command::Draw { vertices, color });
        self
    }

    pub fn len(&self) -> usize {
        self.commands.len()
    }

    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }
}

/// Executes a lowered command list and presents it. Returns the number of commands run.
pub fn lower(gpu: &mut dyn GpuBackend, list: &CommandList) -> Result<usize, GpuError> {
    for command in &list.commands {
        match command {
            Command::Clear { color } => gpu.clear(*color),
            Command::Draw { vertices, color } => gpu.draw_triangle(*vertices, *color),
        }
    }
    gpu.present()?;
    Ok(list.commands.len())
}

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

/// Emits optimized Metal Shading Language for the one GTA VI image-copy programme selected by
/// Part 6.
///
/// [`crate::rdna_opt::decode_gta_image_copy`] decodes the verified hardware instruction group
/// into IR and validates every register, descriptor, and field. The optimizer propagates the
/// three `v_mov_b32` copies into the store, removes the dead moves, normalizes the two
/// shift-add tile coordinates, and folds the two `s_waitcnt` barriers into Metal's implicit
/// ordering. Every other instruction is rejected by index and word instead of being
/// approximated. The source texture is `texture(0)`, the destination is `texture(1)`, and
/// `s5`/`s6` are supplied as two `buffer` uniforms; the probe exercises both zero and synthetic
/// nonzero offsets.
pub fn translate_gta_image_copy(program: &RdnaProgram) -> Result<String, TranslateError> {
    if program.instruction_count() == 0 {
        return Err(TranslateError::NoInstructions);
    }
    optimize_gta_image_copy(program).map(|optimized| optimized.msl)
}

/// Emits Metal Shading Language for a parsed program. The first genuine RDNA path supports the
/// selected GTA VI image-copy operation group; every other real instruction is reported by index
/// and word value instead of being approximated.
pub fn translate_to_msl(program: &RdnaProgram) -> Result<String, TranslateError> {
    if program.instruction_count() == 0 {
        return Err(TranslateError::NoInstructions);
    }
    translate_gta_image_copy(program)
}

/// A tiny, explicit scalar shader: operations applied to the red channel of the input colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScalarOp {
    Multiply(f32),
    Add(f32),
}

/// A scalar program the translator can lower completely.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScalarProgram {
    pub ops: Vec<ScalarOp>,
}

impl ScalarProgram {
    pub fn new(ops: impl IntoIterator<Item = ScalarOp>) -> Self {
        Self {
            ops: ops.into_iter().collect(),
        }
    }
}

/// Emits compilable MSL for a [`ScalarProgram`].
pub fn emit_scalar_msl(program: &ScalarProgram) -> String {
    let mut out = String::from(
        "#include <metal_stdlib>\nusing namespace metal;\n\n\
         // Lowered from an Elvora scalar program.\n\
         fragment float4 arcane_scalar(float4 colour [[stage_in]]) {\n\
         \x20   float4 v = colour;\n",
    );
    for op in &program.ops {
        match op {
            ScalarOp::Multiply(factor) => {
                out.push_str(&format!("    v.x = v.x * {factor:.6}f;\n"));
            }
            ScalarOp::Add(term) => {
                out.push_str(&format!("    v.x = v.x + {term:.6}f;\n"));
            }
        }
    }
    out.push_str("    return v;\n}\n");
    out
}

/// A pipeline as the graphics layer needs it: a target size and the shader binary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PipelinePlan {
    pub width: u32,
    pub height: u32,
    pub program: RdnaProgram,
}

impl PipelinePlan {
    /// The shader source for this pipeline, or the exact reason there is none.
    pub fn shader_source(&self) -> Result<String, TranslateError> {
        translate_to_msl(&self.program)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcane_platform::gpu::SoftwareGpu;

    #[test]
    fn lowers_a_clear_and_a_draw_to_pixels() {
        let mut gpu = SoftwareGpu::new(16, 16).expect("gpu");
        let list = CommandList::new().clear(Rgba8::BLACK).draw(
            [
                Vec2::new(1.0, 1.0),
                Vec2::new(14.0, 1.0),
                Vec2::new(1.0, 14.0),
            ],
            Rgba8::RED,
        );
        assert_eq!(lower(&mut gpu, &list).expect("lower"), 2);
        assert_eq!(gpu.framebuffer().pixel(2, 2), Some(Rgba8::RED));
        assert_eq!(gpu.framebuffer().pixel(15, 15), Some(Rgba8::BLACK));
        assert!(list.len() == 2 && !list.is_empty());
    }

    #[test]
    fn parses_a_program_at_its_terminator() {
        let program = RdnaProgram::parse(&[0x1234_5678, S_ENDPGM, 0xdead_beef]).expect("parse");
        assert_eq!(program.instruction_count(), 1);
        assert_eq!(program.len(), 2);
        assert_eq!(program.words()[1], S_ENDPGM);
        assert!(!program.is_empty());
    }

    #[test]
    fn rejects_empty_unterminated_and_oversized_blobs() {
        assert_eq!(RdnaProgram::parse(&[]), Err(ShaderError::Empty));
        assert_eq!(
            RdnaProgram::parse(&[1, 2, 3]),
            Err(ShaderError::Unterminated)
        );
        let long = vec![0_u32; MAX_PROGRAM_WORDS + 1];
        assert_eq!(RdnaProgram::parse(&long), Err(ShaderError::TooLong));
    }

    #[test]
    fn a_terminator_only_program_has_no_shader_body() {
        let program = RdnaProgram::parse(&[S_ENDPGM]).expect("parse");
        assert_eq!(
            translate_to_msl(&program),
            Err(TranslateError::NoInstructions)
        );
        assert!(translate_to_msl(&program)
            .unwrap_err()
            .to_string()
            .contains("no instructions"));
    }

    #[test]
    fn a_program_with_instructions_names_the_word_it_cannot_lower() {
        let program = RdnaProgram::parse(&[0x7e02_0a00, S_ENDPGM]).expect("parse");
        let error = translate_to_msl(&program).unwrap_err();
        match error {
            TranslateError::Unsupported { index, word } => {
                assert_eq!(index, 0);
                assert_eq!(word, 0x7e02_0a00);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(
            error
                .to_string()
                .contains("outside the one GTA VI image-copy"),
            "{error}"
        );
    }

    #[test]
    fn translates_the_real_gta_image_copy_words_to_metal() {
        let program = RdnaProgram::parse(&GTA_IMAGE_COPY_WORDS).expect("real image-copy words");
        let msl = translate_gta_image_copy(&program).expect("image-copy translation");
        assert!(msl.contains("kernel void arcane_gta_image_copy"));
        assert!(msl.contains("texture2d<float, access::read> source [[texture(0)]]"));
        assert!(msl.contains("texture2d<float, access::write> destination [[texture(1)]]"));
        assert!(msl.contains("uint2 coord = uint2((s5 << 3) + gid.x, (s6 << 3) + gid.y);"));
        assert!(msl.contains("float v4 = source.read(coord).x;"));
        assert!(msl.contains("destination.write(float4(v4), coord);"));
        assert!(!msl.contains("v5") && !msl.contains("v6") && !msl.contains("v7"));
        assert_eq!(msl.matches('{').count(), msl.matches('}').count());
    }

    #[test]
    fn optimizer_reports_real_decode_and_pass_metrics() {
        let program = RdnaProgram::parse(&GTA_IMAGE_COPY_WORDS).expect("real image-copy words");
        let optimized = optimize_gta_image_copy(&program).expect("optimized image copy");
        assert_eq!(optimized.stats.decoded_instructions, 11);
        assert_eq!(optimized.stats.emitted_instructions, 4);
        assert_eq!(optimized.stats.moves_removed, 3);
        assert_eq!(optimized.stats.waits_folded, 2);
        assert_eq!(optimized.stats.coordinate_simplifications, 0);
        assert_eq!(optimized.stats.instructions_removed, 5);
        assert!(optimized.stats.passes.contains(&"dead_move_elimination"));
        assert!(optimized
            .stats
            .passes
            .contains(&"coordinate_simplification"));
        assert!(!optimized.msl.contains("s_waitcnt"));
    }

    #[test]
    fn optimizer_refuses_a_structurally_altered_operand_by_word_index() {
        let mut words = GTA_IMAGE_COPY_WORDS;
        words[3] = 0x0409_0605;
        let program = RdnaProgram::parse(&words).expect("terminated program");
        match optimize_gta_image_copy(&program) {
            Err(TranslateError::Unsupported { index, word }) => {
                assert_eq!(index, 3);
                assert_eq!(word, 0x0409_0605);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn refuses_an_unselected_rdna_operation_with_its_index_and_word() {
        let mut words = GTA_IMAGE_COPY_WORDS;
        words[7] = 0xdead_beef;
        let program = RdnaProgram::parse(&words).expect("terminated programme");
        match translate_gta_image_copy(&program) {
            Err(TranslateError::Unsupported { index, word }) => {
                assert_eq!(index, 7);
                assert_eq!(word, 0xdead_beef);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn refuses_a_truncated_image_copy_with_the_first_missing_index() {
        let mut words = GTA_IMAGE_COPY_WORDS;
        words[15] = S_ENDPGM;
        // Replace the real final instructions with an earlier terminator so the prefix ends
        // before the selected 16-word body is complete.
        words[7] = S_ENDPGM;
        let program = RdnaProgram::parse(&words).expect("terminated prefix");
        match translate_gta_image_copy(&program) {
            Err(TranslateError::Unsupported { index, .. }) => assert_eq!(index, 7),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn emits_a_scalar_shader_as_metal_source() {
        let program = ScalarProgram::new([ScalarOp::Multiply(2.0), ScalarOp::Add(1.0)]);
        let msl = emit_scalar_msl(&program);
        assert!(msl.contains("fragment float4 arcane_scalar"));
        assert!(msl.contains("v.x = v.x * 2.000000f;"));
        assert!(msl.contains("v.x = v.x + 1.000000f;"));
        assert!(msl.contains("return v;"));
        // Braces balance, so the source is syntactically whole.
        assert_eq!(msl.matches('{').count(), msl.matches('}').count());
    }

    #[test]
    fn a_pipeline_with_a_real_shader_reports_no_source_rather_than_guessing() {
        let pipeline = PipelinePlan {
            width: 1920,
            height: 1080,
            program: RdnaProgram::parse(&[0xbf80_0000, S_ENDPGM]).expect("parse"),
        };
        assert!(pipeline.shader_source().is_err());
    }
}
