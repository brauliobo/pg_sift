//! Translates `sift-agg-vexpr::VexprProg` (and `InSet` / `FilterClause` /
//! key-agg specs) into Vulkan device [`VkOp`] bytecode mirroring `src/agg/gpu/emit.{h,c}`.

use sift_agg_vexpr::{VecImm, VecOpCode, VexprProg};
use sift_vec::{FilterClause, InSet, PredConst, PredOp, VecTag};

use crate::vk_types::{
    SIFT_VK_MAXAGGS, SIFT_VK_MAXCOLS, SIFT_VK_MAXKEYS, SIFT_VK_NONE8, VkAggSpec, VkCmpOp, VkJob,
    VkOp, VkOpCode, VkValType,
};

pub const SIFT_GPU_EMIT_OPS: usize = 64;
pub const SIFT_GPU_EMIT_POOL: usize = 16_384;
pub const SIFT_GPU_MAX_REGS: u8 = 16;
pub const SIFT_GPU_MAX_MASKS: u8 = 16;

/// Reason why a query expression or aggregate cannot be lowered to Vulkan bytecode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EmitReject {
    TooManyOps(usize),
    TooManyPoolWords(usize),
    TooManyRegs(u8),
    TooManyMasks(u8),
    TooManyCols(usize),
    TooManyKeys(usize),
    TooManyAggs(usize),
    UnsupportedVexprOp(VecOpCode),
    UnsupportedPredicate(PredOp),
    UnsupportedConst,
}

/// Stateful bytecode emitter (`SiftGpuEmit`).
#[derive(Clone, Debug, Default)]
pub struct GpuEmitter {
    pub ops: Vec<VkOp>,
    pub pool: Vec<u32>,
    pub nregs: u8,
    pub nmasks: u8,
    pub col_reg: [Option<u8>; SIFT_VK_MAXCOLS],
    pub ncols: u32,
}

impl GpuEmitter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn alloc_reg(&mut self) -> Result<u8, EmitReject> {
        if self.nregs >= SIFT_GPU_MAX_REGS {
            return Err(EmitReject::TooManyRegs(self.nregs));
        }
        let r = self.nregs;
        self.nregs += 1;
        Ok(r)
    }

    pub fn alloc_mask(&mut self) -> Result<u8, EmitReject> {
        if self.nmasks >= SIFT_GPU_MAX_MASKS {
            return Err(EmitReject::TooManyMasks(self.nmasks));
        }
        let m = self.nmasks;
        self.nmasks += 1;
        Ok(m)
    }

    pub fn push_op(&mut self, op: VkOp) -> Result<(), EmitReject> {
        if self.ops.len() >= SIFT_GPU_EMIT_OPS {
            return Err(EmitReject::TooManyOps(self.ops.len() + 1));
        }
        self.ops.push(op);
        Ok(())
    }

    /// Loads column slot `col` into a register (memoized per column slot).
    pub fn load_col(&mut self, col: usize, val_type: VkValType) -> Result<u8, EmitReject> {
        if col >= SIFT_VK_MAXCOLS {
            return Err(EmitReject::TooManyCols(col + 1));
        }
        if let Some(r) = self.col_reg[col] {
            return Ok(r);
        }
        let r = self.alloc_reg()?;
        self.push_op(VkOp::new(
            VkOpCode::LoadCol,
            r,
            col as u8,
            0,
            val_type as u32,
            0,
            0,
            SIFT_VK_NONE8,
        ))?;
        self.col_reg[col] = Some(r);
        self.ncols = self.ncols.max((col + 1) as u32);
        Ok(r)
    }

    /// Emits an `i64` constant load.
    pub fn load_i64_const(&mut self, val: i64, val_type: VkValType) -> Result<u8, EmitReject> {
        let r = self.alloc_reg()?;
        let (lo, hi) = VkOp::split_i64(val);
        self.push_op(VkOp::new(
            VkOpCode::LoadConst,
            r,
            0,
            0,
            val_type as u32,
            lo,
            hi,
            SIFT_VK_NONE8,
        ))?;
        Ok(r)
    }

    /// Emits an `f64` constant load.
    pub fn load_f64_const(&mut self, val: f64) -> Result<u8, EmitReject> {
        self.load_i64_const(val.to_bits() as i64, VkValType::F64)
    }

    /// Emits an `IN (values...)` membership test into a new mask slot.
    pub fn emit_in_set_i64(
        &mut self,
        src_reg: u8,
        values: &[i64],
        negated: bool,
    ) -> Result<u8, EmitReject> {
        let words_needed = values.len().saturating_mul(2);
        if self.pool.len().saturating_add(words_needed) > SIFT_GPU_EMIT_POOL {
            return Err(EmitReject::TooManyPoolWords(
                self.pool.len().saturating_add(words_needed),
            ));
        }
        let pool_off = self.pool.len() as u32;
        for &v in values {
            let (lo, hi) = VkOp::split_i64(v);
            self.pool.push(lo);
            self.pool.push(hi);
        }
        let m = self.alloc_mask()?;
        self.push_op(VkOp::new(
            VkOpCode::InSet,
            m,
            src_reg,
            0,
            u32::from(negated),
            pool_off,
            values.len() as u32,
            SIFT_VK_NONE8,
        ))?;
        Ok(m)
    }

    /// Translates a `sift-agg-vexpr::VexprProg` directly into device [`VkOp`]s.
    pub fn emit_vexpr(&mut self, prog: &VexprProg) -> Result<u8, EmitReject> {
        if prog.n_regs > SIFT_GPU_MAX_REGS {
            return Err(EmitReject::TooManyRegs(prog.n_regs));
        }
        if prog.n_masks > SIFT_GPU_MAX_MASKS {
            return Err(EmitReject::TooManyMasks(prog.n_masks));
        }
        self.nregs = self.nregs.max(prog.n_regs);
        self.nmasks = self.nmasks.max(prog.n_masks);

        for op in &prog.ops {
            let vk_code = map_vexpr_opcode(op.op)?;
            let vtype = map_vec_tag(op.ty).unwrap_or(VkValType::I64);
            let act = if op.act == 0 { SIFT_VK_NONE8 } else { op.act };

            if matches!(op.op, VecOpCode::LoadCol) {
                let col =
                    usize::try_from(op.aux).map_err(|_| EmitReject::TooManyCols(usize::MAX))?;
                if col >= SIFT_VK_MAXCOLS {
                    return Err(EmitReject::TooManyCols(col + 1));
                }
                self.ncols = self.ncols.max((col + 1) as u32);
                self.col_reg[col] = Some(op.dst);
                self.push_op(VkOp::new(
                    VkOpCode::LoadCol,
                    op.dst,
                    col as u8,
                    0,
                    vtype as u32,
                    0,
                    0,
                    act,
                ))?;
                continue;
            }

            if matches!(op.op, VecOpCode::In) {
                let VecImm::InSet(set) = &op.imm else {
                    return Err(EmitReject::UnsupportedConst);
                };
                let vals = extract_inset_i64(set)?;
                let pool_off = self.pool.len() as u32;
                if self.pool.len().saturating_add(vals.len() * 2) > SIFT_GPU_EMIT_POOL {
                    return Err(EmitReject::TooManyPoolWords(
                        self.pool.len() + vals.len() * 2,
                    ));
                }
                for &v in &vals {
                    let (lo, hi) = VkOp::split_i64(v);
                    self.pool.push(lo);
                    self.pool.push(hi);
                }
                self.push_op(VkOp::new(
                    VkOpCode::InSet,
                    op.dst,
                    op.a,
                    0,
                    u32::from(op.flags.contains(sift_agg_vexpr::VopFlags::NOT_IN)),
                    pool_off,
                    vals.len() as u32,
                    act,
                ))?;
                continue;
            }

            let (imm0, imm1, aux) = match &op.imm {
                VecImm::None => {
                    let a = if matches!(op.op, VecOpCode::Cmp) {
                        ((vtype as u32) << 8) | (op.aux as u32 & 0xFF)
                    } else {
                        op.aux as u32
                    };
                    (0, 0, a)
                }
                VecImm::I64(v) => {
                    let (lo, hi) = VkOp::split_i64(*v);
                    (lo, hi, vtype as u32)
                }
                VecImm::F64(v) => {
                    let (lo, hi) = VkOp::split_i64(v.to_bits() as i64);
                    (lo, hi, VkValType::F64 as u32)
                }
                VecImm::I128(_) | VecImm::Str(_) | VecImm::Like(_) | VecImm::InSet(_) => {
                    return Err(EmitReject::UnsupportedVexprOp(op.op));
                }
            };
            // Invalidate any cached column register overwritten by a value-producing op.
            if !matches!(
                vk_code,
                VkOpCode::Cmp
                    | VkOpCode::IsNull
                    | VkOpCode::MaskAnd
                    | VkOpCode::MaskOr
                    | VkOpCode::MaskNot
                    | VkOpCode::MaskCol
                    | VkOpCode::MaskConst
                    | VkOpCode::MaskBlend
                    | VkOpCode::MaskUnknown
                    | VkOpCode::MaskIsNull
                    | VkOpCode::ActCopy
                    | VkOpCode::ActAnd
                    | VkOpCode::ActAndn
                    | VkOpCode::ActNotFalse
                    | VkOpCode::ActNotValid
                    | VkOpCode::ActUnknown
                    | VkOpCode::SkipIfEmpty
                    | VkOpCode::InSet
            ) {
                for slot in &mut self.col_reg {
                    if *slot == Some(op.dst) {
                        *slot = None;
                    }
                }
            }
            self.push_op(VkOp::new(vk_code, op.dst, op.a, op.b, aux, imm0, imm1, act))?;
        }
        Ok(prog.out)
    }

    /// Translates a `sift-vec::FilterClause` (conjunction of predicates) into a mask slot.
    pub fn emit_filter_clause(&mut self, clause: &FilterClause) -> Result<u8, EmitReject> {
        let mut combined: Option<u8> = None;
        for pred in &clause.preds {
            let val_type = match &pred.rhs {
                PredConst::F64(_) => VkValType::F64,
                PredConst::Int(_) | PredConst::None | PredConst::InSet(_) => VkValType::I64,
                PredConst::I128(_) | PredConst::Str(_) | PredConst::Like(_) => {
                    return Err(EmitReject::UnsupportedConst);
                }
            };
            let col_reg = self.load_col(pred.col, val_type)?;
            let pred_mask = match pred.op {
                PredOp::IsNull => {
                    let m = self.alloc_mask()?;
                    self.push_op(VkOp::new(
                        VkOpCode::IsNull,
                        m,
                        col_reg,
                        0,
                        0,
                        0,
                        0,
                        SIFT_VK_NONE8,
                    ))?;
                    m
                }
                PredOp::NotNull => {
                    let m0 = self.alloc_mask()?;
                    self.push_op(VkOp::new(
                        VkOpCode::IsNull,
                        m0,
                        col_reg,
                        0,
                        0,
                        0,
                        0,
                        SIFT_VK_NONE8,
                    ))?;
                    let m1 = self.alloc_mask()?;
                    self.push_op(VkOp::new(
                        VkOpCode::MaskNot,
                        m1,
                        m0,
                        0,
                        0,
                        0,
                        0,
                        SIFT_VK_NONE8,
                    ))?;
                    m1
                }
                PredOp::In | PredOp::NotIn => match &pred.rhs {
                    PredConst::InSet(set) => {
                        let vals = extract_inset_i64(set)?;
                        self.emit_in_set_i64(col_reg, &vals, matches!(pred.op, PredOp::NotIn))?
                    }
                    _ => return Err(EmitReject::UnsupportedConst),
                },
                cmp => {
                    let cmp_op = map_pred_cmp(cmp)?;
                    let c_reg = match pred.rhs {
                        PredConst::Int(v) => self.load_i64_const(v, VkValType::I64)?,
                        PredConst::F64(v) => self.load_f64_const(v)?,
                        _ => return Err(EmitReject::UnsupportedConst),
                    };
                    let m = self.alloc_mask()?;
                    self.push_op(VkOp::new(
                        VkOpCode::Cmp,
                        m,
                        col_reg,
                        c_reg,
                        ((val_type as u32) << 8) | (cmp_op as u32),
                        0,
                        0,
                        SIFT_VK_NONE8,
                    ))?;
                    m
                }
            };
            combined = Some(match combined {
                None => pred_mask,
                Some(prev) => {
                    let dst = self.alloc_mask()?;
                    self.push_op(VkOp::new(
                        VkOpCode::MaskAnd,
                        dst,
                        prev,
                        pred_mask,
                        0,
                        0,
                        0,
                        SIFT_VK_NONE8,
                    ))?;
                    dst
                }
            });
        }
        Ok(combined.unwrap_or(SIFT_VK_NONE8))
    }

    /// Populates `job` with the emitted bytecode, pool, keys, and aggregates.
    pub fn apply_to_job(
        &self,
        job: &mut VkJob,
        where_slot: u8,
        key_regs: &[u8],
        aggs: &[VkAggSpec],
    ) -> Result<(), EmitReject> {
        if key_regs.len() > SIFT_VK_MAXKEYS {
            return Err(EmitReject::TooManyKeys(key_regs.len()));
        }
        if aggs.len() > SIFT_VK_MAXAGGS {
            return Err(EmitReject::TooManyAggs(aggs.len()));
        }
        job.ncols = self.ncols;
        job.ops = self.ops.clone();
        job.pool = self.pool.clone();
        job.where_slot = where_slot;
        job.key_regs = key_regs.to_vec();
        job.aggs = aggs.to_vec();
        Ok(())
    }
}

fn extract_inset_i64(set: &InSet) -> Result<Vec<i64>, EmitReject> {
    match set {
        InSet::I64 { inner, .. } => Ok(inner.values().to_vec()),
        InSet::I32 { sorted, .. } => Ok(sorted.iter().map(|&x| i64::from(x)).collect()),
        _ => Err(EmitReject::UnsupportedConst),
    }
}

fn map_vec_tag(ty: VecTag) -> Option<VkValType> {
    match ty {
        VecTag::Bool | VecTag::I32 | VecTag::Dict32 => Some(VkValType::I32),
        VecTag::I64 => Some(VkValType::I64),
        VecTag::Num64 => Some(VkValType::Num),
        VecTag::F64 => Some(VkValType::F64),
        _ => None,
    }
}

fn map_vexpr_opcode(op: VecOpCode) -> Result<VkOpCode, EmitReject> {
    match op {
        VecOpCode::LoadCol => Ok(VkOpCode::LoadCol),
        VecOpCode::LoadConst => Ok(VkOpCode::LoadConst),
        VecOpCode::LoadNull => Ok(VkOpCode::LoadNull),
        VecOpCode::Cast => Ok(VkOpCode::Cast),
        VecOpCode::Add => Ok(VkOpCode::Add),
        VecOpCode::Sub => Ok(VkOpCode::Sub),
        VecOpCode::Mul => Ok(VkOpCode::Mul),
        VecOpCode::Div => Ok(VkOpCode::Div),
        VecOpCode::Neg => Ok(VkOpCode::Neg),
        VecOpCode::Abs => Ok(VkOpCode::Abs),
        VecOpCode::Cmp => Ok(VkOpCode::Cmp),
        VecOpCode::In => Ok(VkOpCode::InSet),
        VecOpCode::IsNull => Ok(VkOpCode::IsNull),
        VecOpCode::MaskAnd => Ok(VkOpCode::MaskAnd),
        VecOpCode::MaskOr => Ok(VkOpCode::MaskOr),
        VecOpCode::MaskNot => Ok(VkOpCode::MaskNot),
        VecOpCode::MaskIn => Ok(VkOpCode::MaskCol),
        VecOpCode::MaskConst => Ok(VkOpCode::MaskConst),
        VecOpCode::MaskIsNull => Ok(VkOpCode::MaskIsNull),
        VecOpCode::MaskUnknown => Ok(VkOpCode::MaskUnknown),
        VecOpCode::MaskBlend => Ok(VkOpCode::MaskBlend),
        VecOpCode::InitNull => Ok(VkOpCode::InitNull),
        VecOpCode::Copy => Ok(VkOpCode::Copy),
        VecOpCode::Blend => Ok(VkOpCode::Blend),
        VecOpCode::ActCopy => Ok(VkOpCode::ActCopy),
        VecOpCode::ActAnd => Ok(VkOpCode::ActAnd),
        VecOpCode::ActAndNot => Ok(VkOpCode::ActAndn),
        VecOpCode::ActNotFalse => Ok(VkOpCode::ActNotFalse),
        VecOpCode::ActNotValid => Ok(VkOpCode::ActNotValid),
        VecOpCode::ActUnknown => Ok(VkOpCode::ActUnknown),
        VecOpCode::SkipIfEmpty => Ok(VkOpCode::SkipIfEmpty),
        VecOpCode::Rescale => Ok(VkOpCode::Rescale),
        VecOpCode::DateTrunc => Ok(VkOpCode::DateTrunc),
        VecOpCode::Extract => Ok(VkOpCode::Extract),
        VecOpCode::Mod
        | VecOpCode::MaskCmp
        | VecOpCode::StrUnary
        | VecOpCode::StrSubstr
        | VecOpCode::StrConcat
        | VecOpCode::JsonbText
        | VecOpCode::StrMatch => Err(EmitReject::UnsupportedVexprOp(op)),
    }
}

fn map_pred_cmp(op: PredOp) -> Result<VkCmpOp, EmitReject> {
    match op {
        PredOp::Eq => Ok(VkCmpOp::Eq),
        PredOp::Ne => Ok(VkCmpOp::Ne),
        PredOp::Lt => Ok(VkCmpOp::Lt),
        PredOp::Le => Ok(VkCmpOp::Le),
        PredOp::Gt => Ok(VkCmpOp::Gt),
        PredOp::Ge => Ok(VkCmpOp::Ge),
        other => Err(EmitReject::UnsupportedPredicate(other)),
    }
}
