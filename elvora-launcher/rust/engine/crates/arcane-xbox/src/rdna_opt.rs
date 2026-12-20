//! Decode-to-IR optimization passes for the supported GTA VI RDNA image-copy group.
//!
//! The decoder accepts only the one verified 16-word operation group from `shaders.rpf`
//! stream 477. It extracts opcode and operand fields for that group, validates every
//! producer/consumer relationship, and rejects any other word with
//! [`TranslateError::Unsupported`]. The optimization passes then work on the decoded IR:
//! copy propagation, dead-move elimination, coordinate simplification, and wait/ordering
//! folding. MSL is emitted from the optimized IR.

use crate::graphics::{RdnaProgram, TranslateError};
use crate::shader::S_ENDPGM;
use std::collections::{HashMap, HashSet};

/// A source or destination value in the supported instruction group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value {
    Scalar(u8),
    Vector(u8),
    Constant(u32),
}

/// A restricted coordinate expression. Only integer shift-add expressions are decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expr {
    Value(Value),
    ShiftLeft { value: Box<Expr>, bits: u32 },
    Add { left: Box<Expr>, right: Box<Expr> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitKind {
    Lgkm,
    Vm,
}

/// One decoded instruction in the supported operation group. `ScalarLoadX16`, `Wait`, and
/// `Endpgm` describe hardware operations that become bindings, implicit Metal ordering, or the
/// kernel boundary rather than emitted MSL statements.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IrInst {
    ScalarLoadX16 {
        dst_base: u8,
        addr_base: u8,
        offset: i32,
        soffset: Option<u8>,
    },
    Compute {
        dst: u8,
        expr: Expr,
    },
    Wait {
        kind: WaitKind,
        count: u32,
    },
    ImageLoad {
        dst: u8,
        dst_components: u8,
        addr: u8,
        addr_components: u8,
        rsrc: u8,
        dmask: u8,
        dim: u8,
        unorm: bool,
    },
    Move {
        dst: u8,
        src: Value,
    },
    ImageStore {
        data: u8,
        addr: u8,
        rsrc: u8,
        dmask: u8,
        dim: u8,
        unorm: bool,
        /// Copy-propagated per-channel sources, filled by [`propagate_copies`].
        sources: [Option<Value>; 4],
    },
    Endpgm,
}

/// Pass metrics for the optimizer. `decoded_instructions` counts decoded hardware instructions
/// including the descriptor load and terminator. `emitted_instructions` counts lowered MSL body
/// operations (coordinates, load, store, and any surviving move). `instructions_removed` counts
/// instructions removed by the passes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptimizationStats {
    pub decoded_instructions: usize,
    pub emitted_instructions: usize,
    pub moves_removed: usize,
    pub instructions_removed: usize,
    pub waits_folded: usize,
    pub coordinate_simplifications: usize,
    pub passes: &'static [&'static str],
}

pub const PASSES: &[&str] = &[
    "decode",
    "copy_propagation",
    "dead_move_elimination",
    "coordinate_simplification",
    "wait_folding",
    "msl_emission",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptimizedImageCopy {
    pub msl: String,
    pub stats: OptimizationStats,
}

fn unsupported(words: &[u32], index: usize) -> TranslateError {
    TranslateError::Unsupported {
        index,
        word: words.get(index).copied().unwrap_or(0),
    }
}

fn word_at(words: &[u32], index: usize) -> Result<u32, TranslateError> {
    words
        .get(index)
        .copied()
        .ok_or_else(|| unsupported(words, index))
}

fn source_operand(code: u32) -> Option<Value> {
    match code {
        0..=127 => Some(Value::Scalar(code as u8)),
        128..=192 => Some(Value::Constant(code - 128)),
        256..=511 => Some(Value::Vector((code - 256) as u8)),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug)]
struct SmemLoad {
    dst_base: u8,
    addr_base: u8,
    offset: i32,
    soffset: Option<u8>,
}

/// Decodes `s_load_dwordx16 s[dst:dst+15], s[addr:addr+1], offset/soffset` from two words.
/// Error offsets name the offending word within the pair.
fn decode_smem_x16(w0: u32, w1: u32) -> Result<SmemLoad, usize> {
    if w0 >> 26 != 0x3D || ((w0 >> 18) & 0xFF) != 0x04 {
        return Err(0);
    }
    // SMEM cache bits and reserved bits the supported group leaves clear.
    if ((w0 >> 13) & 0x1F) != 0 {
        return Err(0);
    }
    if ((w1 >> 21) & 0xF) != 0 {
        return Err(1);
    }
    let dst_base = ((w0 >> 6) & 0x7F) as u8;
    let addr_base = ((w0 & 0x3F) << 1) as u8;
    let offset = ((w1 & 0x1F_FFFF) << 11) as i32 >> 11;
    let soffset_code = ((w1 >> 25) & 0x7F) as u8;
    let soffset = (soffset_code != 125).then_some(soffset_code);
    Ok(SmemLoad {
        dst_base,
        addr_base,
        offset,
        soffset,
    })
}

/// Decodes `v_lshl_add_u32 vdst, src0, literal_shift, src2` from a VOP3 pair.
fn decode_lshl_add(w0: u32, w1: u32) -> Result<(u8, Value, u32, Value), usize> {
    if w0 >> 26 != 0x35 || ((w0 >> 16) & 0x3FF) != 0x346 {
        return Err(0);
    }
    if ((w0 >> 8) & 0xFF) != 0 || (w1 >> 27) != 0 {
        return Err(0);
    }
    let dst = (w0 & 0xFF) as u8;
    let src0 = source_operand(w1 & 0x1FF).ok_or(1usize)?;
    let shift = source_operand((w1 >> 9) & 0x1FF).ok_or(1usize)?;
    let src2 = source_operand((w1 >> 18) & 0x1FF).ok_or(1usize)?;
    let Value::Constant(bits) = shift else {
        return Err(1);
    };
    Ok((dst, src0, bits & 31, src2))
}

/// Decodes `v_mov_b32 vdst, src` from a VOP1 word.
fn decode_mov(w0: u32) -> Option<(u8, Value)> {
    if w0 >> 25 != 0x3F || ((w0 >> 9) & 0xFF) != 0x01 {
        return None;
    }
    let dst = ((w0 >> 17) & 0xFF) as u8;
    let src = source_operand(w0 & 0x1FF)?;
    Some((dst, src))
}

/// Decodes the two supported `s_waitcnt` forms: `lgkmcnt(0)` and `vmcnt(0)`.
fn decode_waitcnt(w0: u32) -> Option<WaitKind> {
    if w0 >> 23 != 0x17F || ((w0 >> 16) & 0x7F) != 0x0C {
        return None;
    }
    let imm = (w0 & 0xFFFF) as u16;
    let vm = (imm & 0xF) | ((imm >> 14) << 4);
    let exp = (imm >> 4) & 7;
    let lgkm = (imm >> 8) & 0x3F;
    if exp != 7 {
        return None;
    }
    match (vm, lgkm) {
        (0x3F, 0) => Some(WaitKind::Lgkm),
        (0, 0x3F) => Some(WaitKind::Vm),
        _ => None,
    }
}

fn decode_endpgm(w0: u32) -> bool {
    w0 == S_ENDPGM
}

#[derive(Clone, Copy, Debug)]
struct ImageFields {
    store: bool,
    data: u8,
    addr: u8,
    rsrc: u8,
    dmask: u8,
    dim: u8,
    unorm: bool,
    r128: bool,
    tfe: bool,
    lwe: bool,
    glc: bool,
    slc: bool,
    dlc: bool,
}

fn decode_mimg(w0: u32, w1: u32) -> Result<ImageFields, usize> {
    if w0 >> 26 != 0x3C {
        return Err(0);
    }
    let opcode = ((w0 >> 18) & 0x7F) | ((w0 & 1) << 7);
    let store = match opcode {
        0 => false,
        8 => true,
        _ => return Err(0),
    };
    // Sequential address pair, no NSA extra words.
    if ((w0 >> 1) & 3) != 0 || ((w0 >> 6) & 1) != 0 || ((w0 >> 14) & 1) != 0 {
        return Err(0);
    }
    if (w1 >> 21) != 0 {
        return Err(1);
    }
    Ok(ImageFields {
        store,
        data: ((w1 >> 8) & 0xFF) as u8,
        addr: (w1 & 0xFF) as u8,
        rsrc: (((w1 >> 16) & 0x1F) << 2) as u8,
        dmask: ((w0 >> 8) & 0xF) as u8,
        dim: ((w0 >> 3) & 7) as u8,
        unorm: ((w0 >> 12) & 1) != 0,
        r128: ((w0 >> 15) & 1) != 0,
        tfe: ((w0 >> 16) & 1) != 0,
        lwe: ((w0 >> 17) & 1) != 0,
        glc: ((w0 >> 13) & 1) != 0,
        slc: ((w0 >> 25) & 1) != 0,
        dlc: ((w0 >> 7) & 1) != 0,
    })
}

/// Decodes and validates the one supported GTA VI image-copy operation group into IR.
///
/// The sequence, registers, descriptors, modifiers, and terminator are all checked. The
/// first word outside the supported group is reported as [`TranslateError::Unsupported`].
pub fn decode_gta_image_copy(program: &RdnaProgram) -> Result<Vec<IrInst>, TranslateError> {
    if program.instruction_count() == 0 {
        return Err(TranslateError::NoInstructions);
    }
    let words = program.words();
    let mut ir = Vec::with_capacity(12);

    // 0..=1: s_load_dwordx16 s[8:23], s[8:9], offset 0, soffset NULL.
    let w0 = word_at(words, 0)?;
    let w1 = words.get(1).copied().unwrap_or(0);
    let load = decode_smem_x16(w0, w1).map_err(|offset| unsupported(words, offset))?;
    if load.dst_base != 8 || load.addr_base != 8 {
        return Err(unsupported(words, 0));
    }
    if load.offset != 0 || load.soffset.is_some() {
        return Err(unsupported(words, 1));
    }
    ir.push(IrInst::ScalarLoadX16 {
        dst_base: load.dst_base,
        addr_base: load.addr_base,
        offset: load.offset,
        soffset: load.soffset,
    });

    // 2..=5: v_lshl_add_u32 v2, s5, 3, v0; v_lshl_add_u32 v3, s6, 3, v1.
    for (index, expected_dst, expected_src, expected_add) in
        [(2usize, 2u8, 5u8, 0u8), (4usize, 3u8, 6u8, 1u8)]
    {
        let w0 = word_at(words, index)?;
        let w1 = words.get(index + 1).copied().unwrap_or(0);
        let (dst, src0, bits, src2) =
            decode_lshl_add(w0, w1).map_err(|offset| unsupported(words, index + offset))?;
        if dst != expected_dst {
            return Err(unsupported(words, index));
        }
        if src0 != Value::Scalar(expected_src) || bits != 3 || src2 != Value::Vector(expected_add) {
            return Err(unsupported(words, index + 1));
        }
        let expr = Expr::Add {
            left: Box::new(Expr::ShiftLeft {
                value: Box::new(Expr::Value(src0)),
                bits,
            }),
            right: Box::new(Expr::Value(src2)),
        };
        ir.push(IrInst::Compute { dst, expr });
    }

    // 6: s_waitcnt lgkmcnt(0).
    let wait = word_at(words, 6)?;
    if decode_waitcnt(wait) != Some(WaitKind::Lgkm) {
        return Err(unsupported(words, 6));
    }
    ir.push(IrInst::Wait {
        kind: WaitKind::Lgkm,
        count: 0,
    });

    // 7..=8: image_load v4, v[2:3], s[8:15], dmask 0x1, dim 2D, unorm.
    let w0 = word_at(words, 7)?;
    let w1 = words.get(8).copied().unwrap_or(0);
    let image = decode_mimg(w0, w1).map_err(|offset| unsupported(words, 7 + offset))?;
    if image.store
        || image.dmask != 1
        || image.dim != 1
        || !image.unorm
        || image.r128
        || image.tfe
        || image.lwe
        || image.glc
        || image.slc
        || image.dlc
    {
        return Err(unsupported(words, 7));
    }
    if image.data != 4 || image.addr != 2 || image.rsrc != 8 {
        return Err(unsupported(words, 8));
    }
    ir.push(IrInst::ImageLoad {
        dst: image.data,
        dst_components: image.dmask.count_ones().max(1) as u8,
        addr: image.addr,
        addr_components: 2,
        rsrc: image.rsrc,
        dmask: image.dmask,
        dim: image.dim,
        unorm: image.unorm,
    });

    // 9: s_waitcnt vmcnt(0).
    let wait = word_at(words, 9)?;
    if decode_waitcnt(wait) != Some(WaitKind::Vm) {
        return Err(unsupported(words, 9));
    }
    ir.push(IrInst::Wait {
        kind: WaitKind::Vm,
        count: 0,
    });

    // 10..=12: v_mov_b32 v5, v4; v6, v4; v7, v4.
    for (index, expected_dst) in [(10usize, 5u8), (11, 6), (12, 7)] {
        let w0 = word_at(words, index)?;
        let (dst, src) = decode_mov(w0).ok_or_else(|| unsupported(words, index))?;
        if dst != expected_dst || src != Value::Vector(4) {
            return Err(unsupported(words, index));
        }
        ir.push(IrInst::Move { dst, src });
    }

    // 13..=14: image_store v[4:7], v[2:3], s[16:23], dmask 0xf, dim 2D, unorm.
    let w0 = word_at(words, 13)?;
    let w1 = words.get(14).copied().unwrap_or(0);
    let image = decode_mimg(w0, w1).map_err(|offset| unsupported(words, 13 + offset))?;
    if !image.store
        || image.dmask != 0xF
        || image.dim != 1
        || !image.unorm
        || image.r128
        || image.tfe
        || image.lwe
        || image.glc
        || image.slc
        || image.dlc
    {
        return Err(unsupported(words, 13));
    }
    if image.data != 4 || image.addr != 2 || image.rsrc != 16 {
        return Err(unsupported(words, 14));
    }
    ir.push(IrInst::ImageStore {
        data: image.data,
        addr: image.addr,
        rsrc: image.rsrc,
        dmask: image.dmask,
        dim: image.dim,
        unorm: image.unorm,
        sources: [None; 4],
    });

    // 15: s_endpgm.
    let end = word_at(words, 15)?;
    if !decode_endpgm(end) {
        return Err(unsupported(words, 15));
    }
    ir.push(IrInst::Endpgm);
    Ok(ir)
}

fn active_channels(dmask: u8) -> impl Iterator<Item = u8> {
    (0..4u8).filter(move |channel| dmask == 0 || (dmask & (1 << channel)) != 0)
}

fn resolve_value(value: Value, copies: &HashMap<u8, Value>) -> Value {
    let mut current = value;
    for _ in 0..8 {
        let Value::Vector(register) = current else {
            break;
        };
        let Some(next) = copies.get(&register).copied() else {
            break;
        };
        if next == current {
            break;
        }
        current = next;
    }
    current
}

fn invalidate_written(copies: &mut HashMap<u8, Value>, dst: u8, count: u8) {
    let end = dst.saturating_add(count);
    copies.retain(|register, value| {
        let key_clash = *register >= dst && *register < end;
        let value_clash = matches!(value, Value::Vector(r) if *r >= dst && *r < end);
        !key_clash && !value_clash
    });
}

fn resolve_expr(expr: &mut Expr, copies: &HashMap<u8, Value>) {
    match expr {
        Expr::Value(value) => *value = resolve_value(*value, copies),
        Expr::ShiftLeft { value, .. } => resolve_expr(value, copies),
        Expr::Add { left, right } => {
            resolve_expr(left, copies);
            resolve_expr(right, copies);
        }
    }
}

/// Substitutes `v_mov_b32` copies into later consumers, including the image-store channels.
pub fn propagate_copies(ir: &mut [IrInst]) {
    let mut copies: HashMap<u8, Value> = HashMap::new();
    for inst in ir.iter_mut() {
        match inst {
            IrInst::ScalarLoadX16 { .. } | IrInst::Wait { .. } | IrInst::Endpgm => {}
            IrInst::Move { dst, src } => {
                let resolved = resolve_value(*src, &copies);
                *src = resolved;
                copies.insert(*dst, resolved);
            }
            IrInst::Compute { dst, expr } => {
                resolve_expr(expr, &copies);
                invalidate_written(&mut copies, *dst, 1);
            }
            IrInst::ImageLoad {
                dst,
                dst_components,
                ..
            } => {
                invalidate_written(&mut copies, *dst, *dst_components);
            }
            IrInst::ImageStore {
                data,
                dmask,
                sources,
                ..
            } => {
                for channel in active_channels(*dmask) {
                    let raw = Value::Vector(data.saturating_add(channel));
                    let resolved = resolve_value(raw, &copies);
                    sources[usize::from(channel)] = Some(resolved);
                }
            }
        }
    }
}

fn collect_expr_vectors(expr: &Expr, live: &mut HashSet<u8>) {
    match expr {
        Expr::Value(Value::Vector(register)) => {
            live.insert(*register);
        }
        Expr::Value(_) => {}
        Expr::ShiftLeft { value, .. } => collect_expr_vectors(value, live),
        Expr::Add { left, right } => {
            collect_expr_vectors(left, live);
            collect_expr_vectors(right, live);
        }
    }
}

/// Removes `v_mov_b32` instructions whose destination is never read by a later instruction.
pub fn eliminate_dead_moves(ir: &mut Vec<IrInst>, stats: &mut OptimizationStats) {
    let mut live: HashSet<u8> = HashSet::new();
    let mut keep = vec![true; ir.len()];
    for index in (0..ir.len()).rev() {
        let kept = match &ir[index] {
            IrInst::ImageStore {
                data,
                dmask,
                sources,
                ..
            } => {
                for channel in active_channels(*dmask) {
                    let value = sources[usize::from(channel)]
                        .unwrap_or(Value::Vector(data.saturating_add(channel)));
                    if let Value::Vector(register) = value {
                        live.insert(register);
                    }
                }
                true
            }
            IrInst::Move { dst, src } => {
                if live.contains(dst) {
                    live.remove(dst);
                    if let Value::Vector(register) = *src {
                        live.insert(register);
                    }
                    true
                } else {
                    stats.moves_removed += 1;
                    false
                }
            }
            IrInst::Compute { dst, expr } => {
                live.remove(dst);
                collect_expr_vectors(expr, &mut live);
                true
            }
            IrInst::ImageLoad {
                dst,
                dst_components,
                ..
            } => {
                for offset in 0..*dst_components {
                    live.remove(&dst.saturating_add(offset));
                }
                true
            }
            IrInst::ScalarLoadX16 { .. } | IrInst::Wait { .. } | IrInst::Endpgm => true,
        };
        keep[index] = kept;
    }
    let mut cursor = 0usize;
    ir.retain(|_| {
        let kept = keep[cursor];
        cursor += 1;
        kept
    });
}

fn simplify_expr(expr: Expr, folds: &mut usize) -> Expr {
    match expr {
        Expr::Value(value) => Expr::Value(value),
        Expr::ShiftLeft { value, bits } => {
            let value = simplify_expr(*value, folds);
            if bits == 0 {
                *folds += 1;
                return value;
            }
            if let Expr::Value(Value::Constant(constant)) = value {
                *folds += 1;
                return Expr::Value(Value::Constant(constant.wrapping_shl(bits & 31)));
            }
            Expr::ShiftLeft {
                value: Box::new(value),
                bits,
            }
        }
        Expr::Add { left, right } => {
            let left = simplify_expr(*left, folds);
            let right = simplify_expr(*right, folds);
            match (&left, &right) {
                (_, Expr::Value(Value::Constant(0))) => {
                    *folds += 1;
                    left
                }
                (Expr::Value(Value::Constant(0)), _) => {
                    *folds += 1;
                    right
                }
                (Expr::Value(Value::Constant(a)), Expr::Value(Value::Constant(b))) => {
                    *folds += 1;
                    Expr::Value(Value::Constant(a.wrapping_add(*b)))
                }
                _ => Expr::Add {
                    left: Box::new(left),
                    right: Box::new(right),
                },
            }
        }
    }
}

/// Folds coordinate identities (`<< 0`, `+ 0`, constant shift/add) and counts only actual
/// expression changes. A coordinate already in compact shift-add form is left unchanged and
/// adds nothing to the metric.
pub fn simplify_coordinates(ir: &mut [IrInst], stats: &mut OptimizationStats) {
    for inst in ir.iter_mut() {
        if let IrInst::Compute { expr, .. } = inst {
            let mut folds = 0;
            *expr = simplify_expr(expr.clone(), &mut folds);
            stats.coordinate_simplifications += folds;
        }
    }
}

/// Removes explicit `s_waitcnt` instructions. Metal command order supplies the ordering the
/// two waits requested, so they become no emitted statements.
pub fn fold_waits(ir: &mut Vec<IrInst>, stats: &mut OptimizationStats) {
    ir.retain(|inst| {
        if matches!(inst, IrInst::Wait { .. }) {
            stats.waits_folded += 1;
            false
        } else {
            true
        }
    });
}

fn coord_text(expr: &Expr) -> Option<String> {
    let Expr::Add { left, right } = expr else {
        return None;
    };
    let Expr::ShiftLeft { value, bits } = left.as_ref() else {
        return None;
    };
    let Expr::Value(Value::Scalar(sgpr)) = value.as_ref() else {
        return None;
    };
    let Expr::Value(Value::Vector(lane)) = right.as_ref() else {
        return None;
    };
    let axis = match lane {
        0 => "x",
        1 => "y",
        _ => return None,
    };
    Some(format!("(s{sgpr} << {bits}) + gid.{axis}"))
}

fn invalid_ir() -> TranslateError {
    TranslateError::Unsupported { index: 0, word: 0 }
}

fn emit_msl(ir: &[IrInst], stats: &OptimizationStats) -> Result<String, TranslateError> {
    let mut coords: [Option<String>; 2] = [None, None];
    let mut load_register = None;
    let mut store: Option<(u8, [Option<Value>; 4])> = None;
    let mut descriptor_load = false;
    let mut endpgm = false;
    for inst in ir {
        match inst {
            IrInst::ScalarLoadX16 { .. } => descriptor_load = true,
            IrInst::Compute { dst, expr } => {
                let text = coord_text(expr).ok_or_else(invalid_ir)?;
                match dst {
                    2 => coords[0] = Some(text),
                    3 => coords[1] = Some(text),
                    _ => return Err(invalid_ir()),
                }
            }
            IrInst::ImageLoad {
                dst,
                rsrc,
                dmask,
                dst_components,
                ..
            } => {
                if *dst != 4 || *rsrc != 8 || *dmask != 1 || *dst_components != 1 {
                    return Err(invalid_ir());
                }
                load_register = Some(*dst);
            }
            IrInst::ImageStore {
                data,
                rsrc,
                dmask,
                sources,
                ..
            } => {
                if *data != 4 || *rsrc != 16 || *dmask != 0xF {
                    return Err(invalid_ir());
                }
                store = Some((*data, *sources));
            }
            IrInst::Move { .. } | IrInst::Wait { .. } => return Err(invalid_ir()),
            IrInst::Endpgm => endpgm = true,
        }
    }
    let (Some(x), Some(y), Some(load_register), Some((store_data, sources))) = (
        coords[0].as_deref(),
        coords[1].as_deref(),
        load_register,
        store,
    ) else {
        return Err(invalid_ir());
    };
    if !descriptor_load || !endpgm {
        return Err(invalid_ir());
    }
    let channels: Vec<Value> = (0..4u8)
        .map(|channel| {
            sources[usize::from(channel)]
                .unwrap_or(Value::Vector(store_data.saturating_add(channel)))
        })
        .collect();
    let store_value = if channels.windows(2).all(|pair| pair[0] == pair[1]) {
        match channels[0] {
            Value::Vector(register) => format!("float4(v{register})"),
            Value::Scalar(register) => format!("float4(float(s{register}))"),
            Value::Constant(constant) => format!("float4({constant}.0f)"),
        }
    } else {
        let parts: Vec<String> = channels
            .iter()
            .map(|value| match value {
                Value::Vector(register) => format!("v{register}"),
                Value::Scalar(register) => format!("float(s{register})"),
                Value::Constant(constant) => format!("{constant}.0f"),
            })
            .collect();
        format!("float4({})", parts.join(", "))
    };
    let mut out = String::new();
    out.push_str("#include <metal_stdlib>\nusing namespace metal;\n\n");
    out.push_str("// GTA VI shaders.rpf stream 477: 2D image copy.\n");
    out.push_str(&format!(
        "// RDNA optimizer: {} move(s) removed, {} wait(s) folded, {} coordinate simplification(s).\n",
        stats.moves_removed, stats.waits_folded, stats.coordinate_simplifications
    ));
    out.push_str("kernel void arcane_gta_image_copy(\n");
    out.push_str("    texture2d<float, access::read> source [[texture(0)]],\n");
    out.push_str("    texture2d<float, access::write> destination [[texture(1)]],\n");
    out.push_str("    constant uint &s5 [[buffer(0)]],\n");
    out.push_str("    constant uint &s6 [[buffer(1)]],\n");
    out.push_str("    uint2 gid [[thread_position_in_grid]]) {\n");
    out.push_str(&format!("    uint2 coord = uint2({x}, {y});\n"));
    out.push_str(&format!(
        "    float v{load_register} = source.read(coord).x;\n"
    ));
    out.push_str(&format!("    destination.write({store_value}, coord);\n"));
    out.push_str("}\n");
    Ok(out)
}

/// Decodes, optimizes, and emits MSL for the one supported GTA VI image-copy group.
pub fn optimize_gta_image_copy(
    program: &RdnaProgram,
) -> Result<OptimizedImageCopy, TranslateError> {
    let mut ir = decode_gta_image_copy(program)?;
    let decoded_instructions = ir.len();
    let mut stats = OptimizationStats {
        decoded_instructions,
        emitted_instructions: 0,
        moves_removed: 0,
        instructions_removed: 0,
        waits_folded: 0,
        coordinate_simplifications: 0,
        passes: PASSES,
    };
    propagate_copies(&mut ir);
    eliminate_dead_moves(&mut ir, &mut stats);
    simplify_coordinates(&mut ir, &mut stats);
    fold_waits(&mut ir, &mut stats);
    stats.instructions_removed = stats.moves_removed + stats.waits_folded;
    stats.emitted_instructions = ir
        .iter()
        .filter(|inst| {
            matches!(
                inst,
                IrInst::Compute { .. }
                    | IrInst::Move { .. }
                    | IrInst::ImageLoad { .. }
                    | IrInst::ImageStore { .. }
            )
        })
        .count();
    let msl = emit_msl(&ir, &stats)?;
    Ok(OptimizedImageCopy { msl, stats })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphics::GTA_IMAGE_COPY_WORDS;

    fn real_program() -> RdnaProgram {
        RdnaProgram::parse(&GTA_IMAGE_COPY_WORDS).expect("real image-copy words")
    }

    fn expect_unsupported(words: &[u32], expected_index: usize) -> TranslateError {
        let program = RdnaProgram::parse(words).expect("terminated program");
        match decode_gta_image_copy(&program) {
            Err(error @ TranslateError::Unsupported { index, .. }) => {
                assert_eq!(index, expected_index, "{error}");
                error
            }
            other => panic!("expected unsupported at {expected_index}, got {other:?}"),
        }
    }

    #[test]
    fn decodes_the_real_group_into_ir() {
        let ir = decode_gta_image_copy(&real_program()).expect("decode");
        assert_eq!(ir.len(), 11);
        assert!(matches!(
            ir[0],
            IrInst::ScalarLoadX16 {
                dst_base: 8,
                addr_base: 8,
                offset: 0,
                soffset: None
            }
        ));
        assert!(matches!(ir[1], IrInst::Compute { dst: 2, .. }));
        assert!(matches!(ir[2], IrInst::Compute { dst: 3, .. }));
        assert!(matches!(
            ir[3],
            IrInst::Wait {
                kind: WaitKind::Lgkm,
                count: 0
            }
        ));
        assert!(matches!(
            ir[4],
            IrInst::ImageLoad {
                dst: 4,
                dst_components: 1,
                addr: 2,
                rsrc: 8,
                dmask: 1,
                dim: 1,
                unorm: true,
                ..
            }
        ));
        assert!(matches!(
            ir[5],
            IrInst::Wait {
                kind: WaitKind::Vm,
                count: 0
            }
        ));
        for (offset, expected) in [(6usize, 5u8), (7, 6), (8, 7)] {
            assert_eq!(
                ir[offset],
                IrInst::Move {
                    dst: expected,
                    src: Value::Vector(4)
                }
            );
        }
        assert!(matches!(
            ir[9],
            IrInst::ImageStore {
                data: 4,
                addr: 2,
                rsrc: 16,
                dmask: 0xF,
                dim: 1,
                unorm: true,
                ..
            }
        ));
        assert!(matches!(ir[10], IrInst::Endpgm));
    }

    #[test]
    fn optimizes_the_real_group_and_emits_compact_msl() {
        let optimized = optimize_gta_image_copy(&real_program()).expect("optimize");
        let stats = &optimized.stats;
        assert_eq!(stats.decoded_instructions, 11);
        assert_eq!(stats.emitted_instructions, 4);
        assert_eq!(stats.moves_removed, 3);
        assert_eq!(stats.waits_folded, 2);
        assert_eq!(stats.instructions_removed, 5);
        assert_eq!(
            stats.coordinate_simplifications, 0,
            "the real shift-add coordinates are already compact"
        );
        assert_eq!(stats.passes, PASSES);
        let msl = &optimized.msl;
        assert!(msl.contains("kernel void arcane_gta_image_copy"));
        assert!(msl.contains("texture2d<float, access::read> source [[texture(0)]]"));
        assert!(msl.contains("texture2d<float, access::write> destination [[texture(1)]]"));
        assert!(msl.contains("constant uint &s5 [[buffer(0)]]"));
        assert!(msl.contains("constant uint &s6 [[buffer(1)]]"));
        assert!(msl.contains("uint2 coord = uint2((s5 << 3) + gid.x, (s6 << 3) + gid.y);"));
        assert!(msl.contains("float v4 = source.read(coord).x;"));
        assert!(msl.contains("destination.write(float4(v4), coord);"));
        assert!(!msl.contains("v5") && !msl.contains("v6") && !msl.contains("v7"));
        assert!(!msl.contains("s_waitcnt"));
        assert_eq!(msl.matches('{').count(), msl.matches('}').count());
    }

    #[test]
    fn copy_propagation_collapses_store_channels_and_dead_moves() {
        let mut ir = decode_gta_image_copy(&real_program()).expect("decode");
        propagate_copies(&mut ir);
        let store = ir
            .iter()
            .find_map(|inst| match inst {
                IrInst::ImageStore { sources, .. } => Some(*sources),
                _ => None,
            })
            .expect("store");
        assert_eq!(store, [Some(Value::Vector(4)); 4]);
        let mut stats = OptimizationStats {
            decoded_instructions: ir.len(),
            emitted_instructions: 0,
            moves_removed: 0,
            instructions_removed: 0,
            waits_folded: 0,
            coordinate_simplifications: 0,
            passes: PASSES,
        };
        eliminate_dead_moves(&mut ir, &mut stats);
        assert_eq!(stats.moves_removed, 3);
        assert!(!ir.iter().any(|inst| matches!(inst, IrInst::Move { .. })));
    }

    #[test]
    fn coordinate_simplification_folds_identities_and_constants() {
        let mut folds = 0;
        let zero_shift = Expr::ShiftLeft {
            value: Box::new(Expr::Value(Value::Scalar(5))),
            bits: 0,
        };
        assert_eq!(
            simplify_expr(zero_shift, &mut folds),
            Expr::Value(Value::Scalar(5))
        );
        assert_eq!(folds, 1);
        folds = 0;
        let add_zero = Expr::Add {
            left: Box::new(Expr::Value(Value::Vector(0))),
            right: Box::new(Expr::Value(Value::Constant(0))),
        };
        assert_eq!(
            simplify_expr(add_zero, &mut folds),
            Expr::Value(Value::Vector(0))
        );
        assert_eq!(folds, 1);
        folds = 0;
        let constant_shift = Expr::ShiftLeft {
            value: Box::new(Expr::Value(Value::Constant(5))),
            bits: 2,
        };
        assert_eq!(
            simplify_expr(constant_shift, &mut folds),
            Expr::Value(Value::Constant(20))
        );
        folds = 0;
        let constant_add = Expr::Add {
            left: Box::new(Expr::Value(Value::Constant(7))),
            right: Box::new(Expr::Value(Value::Constant(9))),
        };
        assert_eq!(
            simplify_expr(constant_add, &mut folds),
            Expr::Value(Value::Constant(16))
        );
        assert_eq!(folds, 1);
    }

    #[test]
    fn wait_folding_removes_both_supported_waits() {
        let mut ir = decode_gta_image_copy(&real_program()).expect("decode");
        let mut stats = OptimizationStats {
            decoded_instructions: ir.len(),
            emitted_instructions: 0,
            moves_removed: 0,
            instructions_removed: 0,
            waits_folded: 0,
            coordinate_simplifications: 0,
            passes: PASSES,
        };
        fold_waits(&mut ir, &mut stats);
        assert_eq!(stats.waits_folded, 2);
        assert!(!ir.iter().any(|inst| matches!(inst, IrInst::Wait { .. })));
    }

    #[test]
    fn refuses_altered_operands_at_the_word_that_carries_them() {
        let mut words = GTA_IMAGE_COPY_WORDS;
        words[0] = 0xDEAD_BEEF;
        expect_unsupported(&words, 0);

        let mut words = GTA_IMAGE_COPY_WORDS;
        words[1] = 0xFA00_0010;
        expect_unsupported(&words, 1);

        let mut words = GTA_IMAGE_COPY_WORDS;
        words[2] = 0xD746_0009;
        expect_unsupported(&words, 2);

        let mut words = GTA_IMAGE_COPY_WORDS;
        words[3] = 0x0409_0605;
        expect_unsupported(&words, 3);

        let mut words = GTA_IMAGE_COPY_WORDS;
        words[6] = 0xBF8C_3F70;
        expect_unsupported(&words, 6);

        let mut words = GTA_IMAGE_COPY_WORDS;
        words[7] = 0xF400_1108;
        expect_unsupported(&words, 7);

        let mut words = GTA_IMAGE_COPY_WORDS;
        words[8] = 0x0002_0403;
        expect_unsupported(&words, 8);

        let mut words = GTA_IMAGE_COPY_WORDS;
        words[9] = 0xBF8C_C07F;
        expect_unsupported(&words, 9);

        let mut words = GTA_IMAGE_COPY_WORDS;
        words[10] = 0x7E0A_0305;
        expect_unsupported(&words, 10);

        let mut words = GTA_IMAGE_COPY_WORDS;
        words[13] = 0xF020_1E08;
        expect_unsupported(&words, 13);

        let mut words = GTA_IMAGE_COPY_WORDS;
        words[14] = 0x0004_0403;
        expect_unsupported(&words, 14);
    }

    #[test]
    fn refuses_a_terminator_inside_the_group_and_a_missing_group() {
        let mut words = GTA_IMAGE_COPY_WORDS;
        words[7] = S_ENDPGM;
        expect_unsupported(&words, 7);

        let only_end = RdnaProgram::parse(&[S_ENDPGM]).expect("terminator");
        assert_eq!(
            optimize_gta_image_copy(&only_end),
            Err(TranslateError::NoInstructions)
        );
    }
}
