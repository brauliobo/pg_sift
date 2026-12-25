//! 16-register / 16-mask 3VL register virtual machine (`VexprCtx`).
//!
//! Mirrors `src/agg/vexpr/vexpr.c`: executes [`VexprProg`] over up to 2048 rows
//! with strict 3VL boolean propagation, `VOP_ACT_*` liveness gating,
//! `VOP_SKIP_IF_EMPTY` dead-branch skipping, and exact row-major [`FailTracker`]
//! error precedence.

use std::sync::Arc;

use sift_vec::{
    BitMask2048, ByteArena, ColData, ColVec, OffsetStrView, OwnedColData, OwnedColVec,
    STRVIEW_INLINE_MAX, VEC_LEN, VecTag, vec_word_count,
};

use crate::fail::{FailTracker, VexprBatchError};
use crate::ir::{VEXPR_MAX_MASKS, VEXPR_MAX_REGS, VecImm, VecOp, VecOpCode, VexprProg};
use crate::jsonb_slice::PgExprHost;
use crate::vm_ops;

/// 3VL boolean register: `true_bits` is a subset of `known_bits`; rows with
/// `known == 0` are SQL `UNKNOWN` (`NULL`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VMask {
    pub true_bits: BitMask2048,
    pub known_bits: BitMask2048,
}

/// Borrowed boolean input slot for [`VexprIn`] (`SiftVexprMaskIn`).
#[derive(Clone, Copy, Debug)]
pub struct VexprMaskIn<'a> {
    pub bits: &'a BitMask2048,
    pub valid: Option<&'a BitMask2048>,
}

/// Input columns and boolean masks for [`VexprCtx::eval`].
#[derive(Clone, Copy, Debug)]
pub struct VexprIn<'a> {
    pub cols: &'a [ColVec<'a>],
    pub masks: &'a [VexprMaskIn<'a>],
}

impl<'a> VexprIn<'a> {
    pub const fn cols_only(cols: &'a [ColVec<'a>]) -> Self {
        Self { cols, masks: &[] }
    }
}

/// Output of evaluating a [`VexprProg`] over one batch (`SiftVexprOut`).
#[derive(Clone, Debug)]
pub enum VexprOut {
    Bool(Box<VMask>),
    Value(OwnedColVec),
}

#[derive(Clone, Debug)]
pub(crate) enum RegBuf {
    Empty,
    I32(Vec<i32>),
    I64(Vec<i64>),
    F64(Vec<f64>),
    I128(Vec<i128>),
    Str(Vec<Vec<u8>>),
}

#[derive(Clone, Debug)]
pub(crate) struct RegSlot {
    pub ty: VecTag,
    pub scale: i16,
    pub valid: BitMask2048,
    pub nan: BitMask2048,
    pub has_nan: bool,
    pub buf: RegBuf,
}

impl Default for RegSlot {
    fn default() -> Self {
        Self {
            ty: VecTag::I64,
            scale: 0,
            valid: BitMask2048::ZERO,
            nan: BitMask2048::ZERO,
            has_nan: false,
            buf: RegBuf::Empty,
        }
    }
}

impl RegSlot {
    pub(crate) fn to_owned_col(&self, n_raw: u16) -> OwnedColVec {
        let n = usize::from(n_raw);
        let all_valid = self.valid.popcount_prefix(n_raw) == n_raw && !self.has_nan;
        let valid = (!all_valid).then(|| Box::new(self.valid));
        let nan = self.has_nan.then(|| Box::new(self.nan));

        let data = match (&self.buf, self.ty) {
            (RegBuf::I32(v), _) => OwnedColData::I32(v[..n].to_vec().into_boxed_slice()),
            (RegBuf::I64(v), VecTag::Num64) => OwnedColData::Num64 {
                vals: v[..n].to_vec().into_boxed_slice(),
                scale: self.scale,
                nan,
            },
            (RegBuf::I64(v), _) => OwnedColData::I64(v[..n].to_vec().into_boxed_slice()),
            (RegBuf::F64(v), _) => OwnedColData::F64(v[..n].to_vec().into_boxed_slice()),
            (RegBuf::I128(v), _) => OwnedColData::Num128 {
                vals: v[..n].to_vec().into_boxed_slice(),
                scale: self.scale,
                nan,
            },
            (RegBuf::Str(v), _) => {
                let mut arena = ByteArena::new();
                let mut views = Vec::with_capacity(n);
                for (i, s) in v[..n].iter().enumerate() {
                    if self.valid.get(i) {
                        let ov =
                            OffsetStrView::intern(s, &mut arena).unwrap_or(OffsetStrView::EMPTY);
                        views.push(ov);
                    } else {
                        views.push(OffsetStrView::EMPTY);
                    }
                }
                OwnedColData::Str {
                    views: views.into_boxed_slice(),
                    arena: Arc::new(arena),
                }
            }
            (RegBuf::Empty, VecTag::I32) => OwnedColData::I32(vec![0; n].into_boxed_slice()),
            (RegBuf::Empty, VecTag::F64) => OwnedColData::F64(vec![0.0; n].into_boxed_slice()),
            (RegBuf::Empty, VecTag::Num128) => OwnedColData::Num128 {
                vals: vec![0; n].into_boxed_slice(),
                scale: self.scale,
                nan,
            },
            (RegBuf::Empty, VecTag::Str) => OwnedColData::Str {
                views: vec![OffsetStrView::EMPTY; n].into_boxed_slice(),
                arena: Arc::new(ByteArena::new()),
            },
            (RegBuf::Empty, VecTag::Num64) => OwnedColData::Num64 {
                vals: vec![0; n].into_boxed_slice(),
                scale: self.scale,
                nan,
            },
            (RegBuf::Empty, _) => OwnedColData::I64(vec![0; n].into_boxed_slice()),
        };

        OwnedColVec {
            data,
            valid,
            len: n_raw,
        }
    }
}

pub(crate) fn empty_reg_buf(ty: VecTag, n: usize) -> RegBuf {
    match ty {
        VecTag::I32 | VecTag::Bool => RegBuf::I32(vec![0; n]),
        VecTag::F64 => RegBuf::F64(vec![0.0; n]),
        VecTag::Num128 => RegBuf::I128(vec![0; n]),
        VecTag::Str => RegBuf::Str(vec![Vec::new(); n]),
        _ => RegBuf::I64(vec![0; n]),
    }
}

/// Reusable 16-register / 16-mask execution context (`SiftVexprCtx`).
#[derive(Clone, Debug)]
pub struct VexprCtx {
    pub(crate) regs: [RegSlot; VEXPR_MAX_REGS],
    pub(crate) masks: [VMask; VEXPR_MAX_MASKS],
}

impl Default for VexprCtx {
    fn default() -> Self {
        Self::new()
    }
}

impl VexprCtx {
    pub fn new() -> Self {
        Self {
            regs: core::array::from_fn(|_| RegSlot::default()),
            masks: [VMask::default(); VEXPR_MAX_MASKS],
        }
    }

    /// Evaluates `prog` over `0..n_raw` rows gated by `active`.
    pub fn eval(
        &mut self,
        prog: &VexprProg,
        input: &VexprIn<'_>,
        active: &BitMask2048,
        n_raw: u16,
        _host: Option<&dyn PgExprHost>,
    ) -> Result<VexprOut, VexprBatchError> {
        let n = n_raw.min(VEC_LEN as u16);
        let nw = vec_word_count(n);
        let mut init_act = *active;
        init_act.mask_tail(n);
        self.masks[0] = VMask {
            true_bits: init_act,
            known_bits: init_act,
        };

        let mut fail = FailTracker::new();
        let mut pc = 0usize;
        while pc < prog.ops.len() {
            let op = &prog.ops[pc];
            if op.op == VecOpCode::SkipIfEmpty {
                let slot = usize::from(op.a);
                if self.masks[slot].true_bits.is_empty() {
                    pc += 1 + (op.aux.max(0) as usize);
                } else {
                    pc += 1;
                }
                continue;
            }
            self.exec_op(op, input, n, nw, &mut fail);
            pc += 1;
        }

        fail.into_result()?;

        if prog.out_is_bool {
            Ok(VexprOut::Bool(Box::new(self.masks[usize::from(prog.out)])))
        } else {
            Ok(VexprOut::Value(
                self.regs[usize::from(prog.out)].to_owned_col(n),
            ))
        }
    }

    /// Evaluates a boolean `prog` and intersects `active` with rows evaluating to 3VL `TRUE`.
    pub fn filter(
        &mut self,
        prog: &VexprProg,
        input: &VexprIn<'_>,
        active: &mut BitMask2048,
        n_raw: u16,
        host: Option<&dyn PgExprHost>,
    ) -> Result<u16, VexprBatchError> {
        let n = n_raw.min(VEC_LEN as u16);
        let out = self.eval(prog, input, active, n, host)?;
        if let VexprOut::Bool(vm) = out {
            return Ok(active.bitand_assign(&vm.true_bits, n));
        }
        Ok(active.popcount_prefix(n))
    }

    fn exec_op(
        &mut self,
        op: &VecOp,
        input: &VexprIn<'_>,
        n: u16,
        nw: usize,
        fail: &mut FailTracker,
    ) {
        let act = self.masks[usize::from(op.act)].true_bits;
        let dst = usize::from(op.dst);
        let a = usize::from(op.a);
        let b = usize::from(op.b);
        let c = usize::from(op.c);

        match op.op {
            VecOpCode::LoadCol => self.op_load_col(dst, op, input, n),
            VecOpCode::LoadConst => self.op_load_const(dst, op, n),
            VecOpCode::LoadNull | VecOpCode::InitNull => {
                self.regs[dst] = RegSlot {
                    ty: op.ty,
                    scale: op.scale,
                    valid: BitMask2048::ZERO,
                    nan: BitMask2048::ZERO,
                    has_nan: false,
                    buf: empty_reg_buf(op.ty, usize::from(n)),
                };
            }
            VecOpCode::Copy => {
                let mut cloned = self.regs[a].clone();
                cloned.ty = op.ty;
                cloned.scale = op.scale;
                self.regs[dst] = cloned;
            }
            VecOpCode::Blend => self.op_blend(dst, a, c, n),
            VecOpCode::Add
            | VecOpCode::Sub
            | VecOpCode::Mul
            | VecOpCode::Div
            | VecOpCode::Mod
            | VecOpCode::Neg
            | VecOpCode::Abs => vm_ops::op_arith(self, op, &act, n, nw, fail),
            VecOpCode::Rescale => vm_ops::op_rescale(self, dst, a, op, &act, n, fail),
            VecOpCode::Cast => vm_ops::op_cast(self, dst, a, op, &act, n, fail),
            VecOpCode::Cmp => vm_ops::op_cmp(self, dst, a, b, op, &act, n),
            VecOpCode::In => vm_ops::op_in(self, dst, a, op, &act, n),
            VecOpCode::MaskCmp => vm_ops::op_mask_cmp(self, dst, a, b, op, &act, n, nw),
            VecOpCode::IsNull
            | VecOpCode::MaskConst
            | VecOpCode::MaskUnknown
            | VecOpCode::MaskIn
            | VecOpCode::MaskNot
            | VecOpCode::MaskIsNull
            | VecOpCode::MaskAnd
            | VecOpCode::MaskOr
            | VecOpCode::MaskBlend => self.op_mask_logic(op, input, &act, n, nw),
            VecOpCode::ActCopy => {
                self.masks[dst] = VMask {
                    true_bits: self.masks[a].true_bits,
                    known_bits: self.masks[a].true_bits,
                };
            }
            VecOpCode::ActAnd
            | VecOpCode::ActAndNot
            | VecOpCode::ActNotFalse
            | VecOpCode::ActNotValid
            | VecOpCode::ActUnknown => self.op_act(op.op, dst, a, b, n, nw),
            VecOpCode::DateTrunc => vm_ops::op_date_trunc(self, dst, a, op, &act, n, fail),
            VecOpCode::Extract => vm_ops::op_extract(self, dst, a, op, &act, n),
            VecOpCode::StrUnary => vm_ops::op_str_unary(self, dst, a, op, &act, n),
            VecOpCode::StrSubstr => vm_ops::op_str_substr(self, dst, a, b, c, op, &act, n, fail),
            VecOpCode::StrConcat => vm_ops::op_str_concat(self, dst, a, b, op, &act, n),
            VecOpCode::JsonbText => vm_ops::op_jsonb_text(self, dst, a, b, &act, n, fail),
            VecOpCode::StrMatch => vm_ops::op_str_match(self, dst, a, op, &act, n),
            VecOpCode::SkipIfEmpty => {}
        }
    }

    fn op_mask_logic(
        &mut self,
        op: &VecOp,
        input: &VexprIn<'_>,
        act: &BitMask2048,
        n: u16,
        nw: usize,
    ) {
        let dst = usize::from(op.dst);
        let a = usize::from(op.a);
        let b = usize::from(op.b);
        let c = usize::from(op.c);
        match op.op {
            VecOpCode::IsNull => {
                let neg = op.aux != 0;
                let reg = &self.regs[a];
                let mut t = BitMask2048::ZERO;
                for w in 0..nw {
                    let present = reg.valid.words[w] | reg.nan.words[w];
                    t.words[w] = (if neg { present } else { !present }) & act.words[w];
                }
                t.mask_tail(n);
                self.masks[dst] = VMask {
                    true_bits: t,
                    known_bits: *act,
                };
            }
            VecOpCode::MaskConst => {
                let (t, k) = match op.aux {
                    1 => (*act, *act),
                    0 => (BitMask2048::ZERO, *act),
                    _ => (BitMask2048::ZERO, BitMask2048::ZERO),
                };
                self.masks[dst] = VMask {
                    true_bits: t,
                    known_bits: k,
                };
            }
            VecOpCode::MaskUnknown => self.masks[dst] = VMask::default(),
            VecOpCode::MaskIn => {
                let mut t = BitMask2048::ZERO;
                let mut k = BitMask2048::ZERO;
                if let Some(mi) = input.masks.get(op.aux as usize) {
                    for w in 0..nw {
                        let v = mi.valid.map_or(u64::MAX, |vm| vm.words[w]);
                        k.words[w] = act.words[w] & v;
                        t.words[w] = k.words[w] & mi.bits.words[w];
                    }
                    k.mask_tail(n);
                    t.mask_tail(n);
                }
                self.masks[dst] = VMask {
                    true_bits: t,
                    known_bits: k,
                };
            }
            VecOpCode::MaskNot => {
                let src = self.masks[a];
                let mut t = BitMask2048::ZERO;
                for w in 0..nw {
                    t.words[w] = src.known_bits.words[w] & !src.true_bits.words[w] & act.words[w];
                }
                t.mask_tail(n);
                self.masks[dst] = VMask {
                    true_bits: t,
                    known_bits: src.known_bits,
                };
            }
            VecOpCode::MaskIsNull => {
                let neg = op.aux != 0;
                let src = self.masks[a];
                let mut t = BitMask2048::ZERO;
                for w in 0..nw {
                    let bits = if neg {
                        src.known_bits.words[w]
                    } else {
                        !src.known_bits.words[w]
                    };
                    t.words[w] = bits & act.words[w];
                }
                t.mask_tail(n);
                self.masks[dst] = VMask {
                    true_bits: t,
                    known_bits: *act,
                };
            }
            VecOpCode::MaskAnd | VecOpCode::MaskOr => {
                let is_and = op.op == VecOpCode::MaskAnd;
                let (ma, mb) = (self.masks[a], self.masks[b]);
                let mut t = BitMask2048::ZERO;
                let mut k = BitMask2048::ZERO;
                for w in 0..nw {
                    let (at, ak) = (ma.true_bits.words[w], ma.known_bits.words[w]);
                    let (bt, bk) = (mb.true_bits.words[w], mb.known_bits.words[w]);
                    let m = act.words[w];
                    let (ct, ck) = if is_and {
                        (at & bt, (ak & !at) | (bk & !bt) | (at & bt))
                    } else {
                        (at | bt, at | bt | (ak & bk))
                    };
                    t.words[w] = (ct & m) | (at & !m);
                    k.words[w] = (ck & m) | (ak & !m);
                }
                t.mask_tail(n);
                k.mask_tail(n);
                self.masks[dst] = VMask {
                    true_bits: t,
                    known_bits: k,
                };
            }
            VecOpCode::MaskBlend => {
                let src = self.masks[a];
                let take = self.masks[c].true_bits;
                let mut d = self.masks[dst];
                for w in 0..nw {
                    let m = take.words[w];
                    d.true_bits.words[w] =
                        (d.true_bits.words[w] & !m) | (src.true_bits.words[w] & m);
                    d.known_bits.words[w] =
                        (d.known_bits.words[w] & !m) | (src.known_bits.words[w] & m);
                }
                d.true_bits.mask_tail(n);
                d.known_bits.mask_tail(n);
                self.masks[dst] = d;
            }
            _ => {}
        }
    }

    fn op_act(&mut self, code: VecOpCode, dst: usize, a: usize, b: usize, n: u16, nw: usize) {
        let base = self.masks[a].true_bits;
        let mut out = BitMask2048::ZERO;
        match code {
            VecOpCode::ActAnd => {
                let mb = self.masks[b].true_bits;
                for w in 0..nw {
                    out.words[w] = base.words[w] & mb.words[w];
                }
            }
            VecOpCode::ActAndNot => {
                let mb = self.masks[b].true_bits;
                for w in 0..nw {
                    out.words[w] = base.words[w] & !mb.words[w];
                }
            }
            VecOpCode::ActNotFalse => {
                let mb = self.masks[b];
                for w in 0..nw {
                    out.words[w] =
                        base.words[w] & (mb.true_bits.words[w] | !mb.known_bits.words[w]);
                }
            }
            VecOpCode::ActNotValid => {
                let reg = &self.regs[b];
                for w in 0..nw {
                    out.words[w] = base.words[w] & !(reg.valid.words[w] | reg.nan.words[w]);
                }
            }
            VecOpCode::ActUnknown => {
                let mb = self.masks[b];
                for w in 0..nw {
                    out.words[w] = base.words[w] & !mb.known_bits.words[w];
                }
            }
            _ => {}
        }
        out.mask_tail(n);
        self.masks[dst] = VMask {
            true_bits: out,
            known_bits: out,
        };
    }

    fn op_load_col(&mut self, dst: usize, op: &VecOp, input: &VexprIn<'_>, n_raw: u16) {
        let n = usize::from(n_raw);
        let Some(col) = input.cols.get(op.aux as usize) else {
            self.regs[dst] = RegSlot::default();
            return;
        };
        let mut valid = BitMask2048::ZERO;
        let mut nan = BitMask2048::ZERO;
        let mut has_nan = false;
        for r in 0..n {
            if col.nan_at(r) {
                nan.set(r);
                has_nan = true;
            } else if col.valid_at(r) {
                valid.set(r);
            }
        }
        let buf = match col.data {
            ColData::I32(v) => RegBuf::I32(v[..n].to_vec()),
            ColData::I64(v) | ColData::Num64 { vals: v, .. } => RegBuf::I64(v[..n].to_vec()),
            ColData::F64(v) => RegBuf::F64(v[..n].to_vec()),
            ColData::Num128 { vals, .. } => RegBuf::I128(vals[..n].to_vec()),
            ColData::Str(_)
            | ColData::Dict32 { .. }
            | ColData::Const(sift_vec::ConstVal::Str(_)) => {
                let mut rows = Vec::with_capacity(n);
                let mut tmp = [0u8; STRVIEW_INLINE_MAX];
                for r in 0..n {
                    rows.push(
                        col.str_at(r, &mut tmp)
                            .map_or_else(Vec::new, <[u8]>::to_vec),
                    );
                }
                RegBuf::Str(rows)
            }
            ColData::Bool(v) => RegBuf::I32(v[..n].iter().map(|&b| i32::from(b != 0)).collect()),
            _ => empty_reg_buf(op.ty, n),
        };
        self.regs[dst] = RegSlot {
            ty: op.ty,
            scale: col.data.scale(),
            valid,
            nan,
            has_nan,
            buf,
        };
    }

    fn op_load_const(&mut self, dst: usize, op: &VecOp, n_raw: u16) {
        let n = usize::from(n_raw);
        let buf = match &op.imm {
            VecImm::I64(v) => match op.ty {
                VecTag::I32 => RegBuf::I32(vec![*v as i32; n]),
                VecTag::Num128 => RegBuf::I128(vec![i128::from(*v); n]),
                _ => RegBuf::I64(vec![*v; n]),
            },
            VecImm::I128(v) => RegBuf::I128(vec![*v; n]),
            VecImm::F64(v) => RegBuf::F64(vec![*v; n]),
            VecImm::Str(s) => RegBuf::Str(vec![s.clone(); n]),
            _ => empty_reg_buf(op.ty, n),
        };
        self.regs[dst] = RegSlot {
            ty: op.ty,
            scale: op.scale,
            valid: BitMask2048::all_set(n_raw),
            nan: BitMask2048::ZERO,
            has_nan: false,
            buf,
        };
    }

    fn op_blend(&mut self, dst: usize, src_idx: usize, mask_idx: usize, n: u16) {
        let take = self.masks[mask_idx].true_bits;
        if take.is_empty() {
            return;
        }
        let src = self.regs[src_idx].clone();
        let d = &mut self.regs[dst];
        for r in take.iter_ones(n) {
            let i = usize::from(r);
            if src.valid.get(i) {
                d.valid.set(i);
                d.nan.clear(i);
            } else if src.nan.get(i) {
                d.valid.clear(i);
                d.nan.set(i);
                d.has_nan = true;
            } else {
                d.valid.clear(i);
                d.nan.clear(i);
            }
            match (&mut d.buf, &src.buf) {
                (RegBuf::I32(dv), RegBuf::I32(sv)) => dv[i] = sv[i],
                (RegBuf::I64(dv), RegBuf::I64(sv)) => dv[i] = sv[i],
                (RegBuf::F64(dv), RegBuf::F64(sv)) => dv[i] = sv[i],
                (RegBuf::I128(dv), RegBuf::I128(sv)) => dv[i] = sv[i],
                (RegBuf::Str(dv), RegBuf::Str(sv)) => dv[i] = sv[i].clone(),
                _ => {}
            }
        }
    }
}
