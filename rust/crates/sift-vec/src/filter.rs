//! Vectorized 3VL `FILTER (WHERE ...)` evaluator, exact `clause_pred_reach()`,
//! and 64-clause `FilterPivot` with 64×64 bit-matrix transpose.
//!
//! Mirrors `src/agg/filter/{eval.h,eval.c,pivot.h,pivot.c}` and re-exports
//! adaptive non-raising conjunct ordering from [`crate::adapt`].

use sift_shred::LikePattern;
use sift_simd::{agg as simd_agg, popcount_u64};

pub use crate::adapt::{
    AFILT_ALPHA, AFILT_EPOCH, AFILT_EXPLORE, AFILT_HYSTERESIS, AFILT_SAMPLE, AFILT_W_IO_COLD,
    AFILT_W_IO_WARM, AFILT_WARMUP, AFILT_WINDOW, CostClass, cost_class_ns,
};
use crate::float_ord::f8_cmp;
use crate::inset::{INSET_DICT_LUT_MAX, InSet, eval_lut_u32};
pub use crate::pivot::{FilterPivot, PIVOT_MAX_FILTERS, pivot_transpose64};
use crate::vec::{
    BitMask2048, ColData, ColVec, STRVIEW_INLINE_MAX, StrView, VEC_LEN, vec_word_count,
};

/// Predicate operator mirroring `SiftPredOp` in `src/agg/filter/ffi.h`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum PredOp {
    Eq = 0,
    Ne = 1,
    Lt = 2,
    Le = 3,
    Gt = 4,
    Ge = 5,
    In = 6,
    IsNull = 7,
    NotNull = 8,
    NotIn = 9,
    Like = 10,
    ILike = 11,
}

impl PredOp {
    #[inline]
    pub(crate) const fn as_simd_cmp(self) -> Option<simd_agg::CmpOp> {
        match self {
            Self::Eq => Some(simd_agg::CmpOp::Eq),
            Self::Ne => Some(simd_agg::CmpOp::Ne),
            Self::Lt => Some(simd_agg::CmpOp::Lt),
            Self::Le => Some(simd_agg::CmpOp::Le),
            Self::Gt => Some(simd_agg::CmpOp::Gt),
            Self::Ge => Some(simd_agg::CmpOp::Ge),
            _ => None,
        }
    }

    #[inline]
    pub const fn holds(self, cmp: i32) -> bool {
        match self {
            Self::Eq => cmp == 0,
            Self::Ne => cmp != 0,
            Self::Lt => cmp < 0,
            Self::Le => cmp <= 0,
            Self::Gt => cmp > 0,
            Self::Ge => cmp >= 0,
            _ => false,
        }
    }
}

/// Typed right-hand-side constant of a `FilterPred`.
#[derive(Clone, Debug)]
pub enum PredConst {
    None,
    Int(i64),
    F64(f64),
    I128(i128),
    Str(Vec<u8>),
    InSet(InSet),
    Like(LikePattern),
}

/// One column-vs-constant predicate inside a `FilterClause` (`SiftPred`).
#[derive(Clone, Debug)]
pub struct FilterPred {
    pub op: PredOp,
    /// `0` = standalone conjunct; `g > 0` = arm of consecutive disjunction group `g`.
    pub group: u32,
    /// Index of the column in the batch slice passed to `eval()`.
    pub col: usize,
    pub rhs: PredConst,
    /// Whether evaluating this predicate (or its input column) can raise a PostgreSQL error.
    pub may_raise: bool,
}

impl FilterPred {
    pub const fn is_null(col: usize) -> Self {
        Self {
            op: PredOp::IsNull,
            group: 0,
            col,
            rhs: PredConst::None,
            may_raise: false,
        }
    }
}

/// Conjunction of predicates and flat disjunction groups (`SiftClause`).
#[derive(Clone, Debug, Default)]
pub struct FilterClause {
    pub preds: Vec<FilterPred>,
}

impl FilterClause {
    pub fn new(preds: Vec<FilterPred>) -> Self {
        Self { preds }
    }

    pub fn push(&mut self, pred: FilterPred) {
        self.preds.push(pred);
    }

    /// Returns `true` if any predicate in this clause reads column `col` (`sift_clause_reads`).
    #[inline]
    pub fn reads(&self, col: usize) -> bool {
        self.preds.iter().any(|p| p.col == col)
    }

    /// Evaluates the clause over `0..n_raw`, returning a bitmap of rows where the clause
    /// evaluates to 3VL `TRUE` (`sift_clause_eval`). Bits `>= n_raw` are guaranteed zero.
    pub fn eval(
        &self,
        cols: &[ColVec<'_>],
        n_raw: u16,
        active: Option<&BitMask2048>,
    ) -> BitMask2048 {
        eval_pred_slice(&self.preds, cols, n_raw, active)
    }
}

fn init_active_mask(n_raw: u16, active: Option<&BitMask2048>) -> BitMask2048 {
    match active {
        Some(a) => {
            let mut m = *a;
            m.mask_tail(n_raw);
            m
        }
        None => BitMask2048::all_set(n_raw),
    }
}

fn eval_pred_slice(
    preds: &[FilterPred],
    cols: &[ColVec<'_>],
    n_raw: u16,
    active: Option<&BitMask2048>,
) -> BitMask2048 {
    let n = n_raw.min(VEC_LEN as u16);
    let nw = vec_word_count(n);
    let mut out = init_active_mask(n, active);
    let mut i = 0usize;

    while i < preds.len() {
        let grp = preds[i].group;
        let mut any = BitMask2048::ZERO;

        loop {
            let p = &preds[i];
            i += 1;
            let v = &cols[p.col];

            if matches!(p.op, PredOp::IsNull | PredOp::NotNull) {
                let want_nn = p.op == PredOp::NotNull;
                let nan = v.data.nan_mask();
                for w in 0..nw {
                    let rows = out.words[w] & !any.words[w];
                    if rows == 0 {
                        continue;
                    }
                    let vm = if let ColData::Const(c) = v.data {
                        let non_null = !matches!(c, crate::vec::ConstVal::Null);
                        if non_null { v.valid.word(w) } else { 0 }
                    } else {
                        v.valid.word(w) | nan.word(w)
                    };
                    any.words[w] |= rows & if want_nn { vm } else { !vm };
                }
            } else if active_at_least(&out, &any, nw, 8)
                && eval_pred_vec(p, v, n, nw, &out, &mut any)
            {
                // Vectorized path handled this predicate.
            } else {
                for w in 0..nw {
                    let mut rows = out.words[w] & !any.words[w];
                    while rows != 0 {
                        let bit = rows.trailing_zeros() as usize;
                        rows &= rows - 1;
                        if pred_holds(p, v, w * 64 + bit) {
                            any.words[w] |= 1u64 << bit;
                        }
                    }
                }
            }

            if grp == 0 || i >= preds.len() || preds[i].group != grp {
                break;
            }
        }

        let mut live = 0u64;
        for w in 0..nw {
            out.words[w] &= any.words[w];
            live |= out.words[w];
        }
        if live == 0 {
            break;
        }
    }
    out.mask_tail(n);
    out
}

#[inline]
fn active_at_least(out: &BitMask2048, any: &BitMask2048, nw: usize, min_rows: u32) -> bool {
    let mut cnt = 0u32;
    for w in 0..nw {
        cnt += popcount_u64(out.words[w] & !any.words[w]);
        if cnt >= min_rows {
            return true;
        }
    }
    false
}

#[inline]
fn apply_pred_mask(
    any: &mut BitMask2048,
    out: &BitMask2048,
    v: &ColVec<'_>,
    tmp: &BitMask2048,
    nw: usize,
    invert: bool,
) {
    for w in 0..nw {
        let vm = v.valid.word(w);
        let bits = if invert { !tmp.words[w] } else { tmp.words[w] };
        any.words[w] |= (out.words[w] & !any.words[w]) & vm & bits;
    }
}

#[inline]
fn apply_valid_mask(any: &mut BitMask2048, out: &BitMask2048, v: &ColVec<'_>, nw: usize) {
    for w in 0..nw {
        any.words[w] |= (out.words[w] & !any.words[w]) & v.valid.word(w);
    }
}

fn eval_pred_vec(
    p: &FilterPred,
    v: &ColVec<'_>,
    n_raw: u16,
    nw: usize,
    out: &BitMask2048,
    any: &mut BitMask2048,
) -> bool {
    let n = usize::from(n_raw.min(v.len));

    if matches!(p.op, PredOp::In | PredOp::NotIn) {
        let PredConst::InSet(set) = &p.rhs else {
            return false;
        };
        let neg = p.op == PredOp::NotIn;
        if let Some(res) = set.try_eval_vec(v, n_raw, neg) {
            for w in 0..nw {
                any.words[w] |= (out.words[w] & !any.words[w]) & res.words[w];
            }
            return true;
        }
        return false;
    }

    if v.data.nan_mask().is_present() {
        return false;
    }

    if let (Some(simd_op), PredConst::Int(c)) = (p.op.as_simd_cmp(), &p.rhs) {
        let c = *c;
        match v.data {
            ColData::I64(vals) | ColData::Num64 { vals, .. } => {
                let mut tmp = BitMask2048::ZERO;
                simd_agg::cmp_i64(&mut tmp.words[..nw], &vals[..n], simd_op, c);
                apply_pred_mask(any, out, v, &tmp, nw, false);
                return true;
            }
            ColData::I32(vals) => {
                if let Ok(c32) = i32::try_from(c) {
                    let mut tmp = BitMask2048::ZERO;
                    simd_agg::cmp_i32(&mut tmp.words[..nw], &vals[..n], simd_op, c32);
                    apply_pred_mask(any, out, v, &tmp, nw, false);
                } else if p.op.holds(if c > i64::from(i32::MAX) { -1 } else { 1 }) {
                    apply_valid_mask(any, out, v, nw);
                }
                return true;
            }
            ColData::Bool(_) => {
                let h0 = p.op.holds(i32::from(0 > c) - i32::from(0 < c));
                let h1 = p.op.holds(i32::from(1 > c) - i32::from(1 < c));
                if h0 == h1 {
                    if h0 {
                        apply_valid_mask(any, out, v, nw);
                    }
                    return true;
                }
                return false;
            }
            _ => return false,
        }
    }

    if let (Some(simd_op), PredConst::F64(c), ColData::F64(vals)) =
        (p.op.as_simd_cmp(), &p.rhs, v.data)
    {
        let mut tmp = BitMask2048::ZERO;
        simd_agg::cmp_f64(&mut tmp.words[..nw], &vals[..n], simd_op, *c);
        apply_pred_mask(any, out, v, &tmp, nw, false);
        return true;
    }

    if let (PredOp::Eq | PredOp::Ne, PredConst::Str(target)) = (p.op, &p.rhs) {
        let neg = p.op == PredOp::Ne;
        match v.data {
            ColData::Str(views) => {
                let target_sv = StrView::from_bytes(target);
                let mut tmp = BitMask2048::ZERO;
                for w in 0..nw {
                    let start = w * 64;
                    let end = n.min(start + 64);
                    let vm = v.valid.word(w);
                    let mut word = 0u64;
                    for (j, sv) in views[start..end].iter().enumerate() {
                        if ((vm >> j) & 1) != 0 && sv.content_eq(&target_sv) {
                            word |= 1u64 << j;
                        }
                    }
                    tmp.words[w] = word;
                }
                apply_pred_mask(any, out, v, &tmp, nw, neg);
                return true;
            }
            ColData::Dict32 { codes, dict } => {
                if dict.is_empty() {
                    if neg {
                        apply_valid_mask(any, out, v, nw);
                    }
                    return true;
                }
                if dict.len() > INSET_DICT_LUT_MAX {
                    return false;
                }
                let mut lut = vec![0u8; dict.len()];
                let mut matches = 0usize;
                let mut first = 0u32;
                for (c, slot) in lut.iter_mut().enumerate() {
                    if dict.get(c as u32) == Some(target.as_slice()) {
                        *slot = 1;
                        if matches == 0 {
                            first = c as u32;
                        }
                        matches += 1;
                    }
                }
                if matches == 0 || matches == dict.len() {
                    if (matches == dict.len()) != neg {
                        apply_valid_mask(any, out, v, nw);
                    }
                    return true;
                }
                let mut tmp = BitMask2048::ZERO;
                if matches == 1 {
                    let signed: Vec<i32> = codes[..n].iter().map(|&c| c as i32).collect();
                    simd_agg::cmp_i32(
                        &mut tmp.words[..nw],
                        &signed,
                        simd_agg::CmpOp::Eq,
                        first as i32,
                    );
                } else {
                    tmp = eval_lut_u32(&codes[..n], 0, &lut);
                }
                apply_pred_mask(any, out, v, &tmp, nw, neg);
                return true;
            }
            _ => return false,
        }
    }

    false
}

fn pred_holds(p: &FilterPred, v: &ColVec<'_>, row: usize) -> bool {
    let nan = v.nan_at(row);
    let valid = v.valid_at(row);

    if matches!(p.op, PredOp::IsNull | PredOp::NotNull) {
        return (valid || nan) == (p.op == PredOp::NotNull);
    }

    if matches!(p.op, PredOp::In | PredOp::NotIn) {
        let PredConst::InSet(set) = &p.rhs else {
            return false;
        };
        if set.is_empty_array() {
            return p.op == PredOp::NotIn;
        }
        if p.op == PredOp::NotIn && set.has_null() {
            return false;
        }
        if !(valid || nan) {
            return false;
        }
        let hit = if nan {
            set.has_nan()
        } else {
            set.contains_row(v, row)
        };
        return hit != (p.op == PredOp::NotIn);
    }

    if nan {
        // PG numeric NaN is greater than every finite value (and equal to NaN).
        return matches!(p.op, PredOp::Ne | PredOp::Gt | PredOp::Ge);
    }
    if !valid {
        return false;
    }

    match &p.rhs {
        PredConst::Int(c) => v.int_at(row).is_some_and(|x| p.op.holds(x.cmp(c) as i32)),
        PredConst::I128(c) => v.i128_at(row).is_some_and(|x| p.op.holds(x.cmp(c) as i32)),
        PredConst::F64(c) => v.f64_at(row).is_some_and(|x| p.op.holds(f8_cmp(x, *c))),
        PredConst::Str(target) => {
            let mut buf = [0u8; STRVIEW_INLINE_MAX];
            v.str_at(row, &mut buf)
                .is_some_and(|bytes| p.op.holds(bytes.cmp(target.as_slice()) as i32))
        }
        PredConst::Like(pat) => {
            let mut buf = [0u8; STRVIEW_INLINE_MAX];
            let Some(bytes) = v.str_at(row, &mut buf) else {
                return false;
            };
            match core::str::from_utf8(bytes) {
                Ok(s) => pat.matches(s),
                Err(_) => matches!(pat.test_bytes(bytes), sift_shred::LikeVerdict::Yes),
            }
        }
        PredConst::None | PredConst::InSet(_) => false,
    }
}
