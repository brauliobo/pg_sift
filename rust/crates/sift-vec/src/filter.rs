//! Vectorized 3VL `FILTER (WHERE ...)` evaluator, exact `clause_pred_reach()`,
//! and 64-clause `FilterPivot` with 64×64 bit-matrix transpose.
//!
//! Mirrors `src/agg/filter/{eval.h,eval.c,pivot.h,pivot.c}` and re-exports
//! adaptive non-raising conjunct ordering from [`crate::adapt`].

use sift_host::SiftError;
use sift_shred::LikePattern;
use sift_simd::{agg as simd_agg, popcount_u64};

pub use crate::adapt::{
    AFILT_ALPHA, AFILT_EPOCH, AFILT_EXPLORE, AFILT_HYSTERESIS, AFILT_SAMPLE, AFILT_W_IO_COLD,
    AFILT_W_IO_WARM, AFILT_WARMUP, AFILT_WINDOW, AdaptiveFilter, ConjunctInit, ConjunctState,
    CostClass, cost_class_ns,
};
use crate::batch::{BatchCol, FilterProofMask};
use crate::float_ord::f8_cmp;
use crate::inset::{INSET_DICT_LUT_MAX, InSet, eval_lut_u32};
pub use crate::pivot::{FilterPivot, PIVOT_MAX_FILTERS, pivot_transpose64};
use crate::vec::{
    BitMask2048, ColData, ColVec, STRVIEW_INLINE_MAX, StrView, VEC_LEN, vec_word_count,
};

/// Maximum predicates per static clause (`SIFT_CLAUSE_MAX_PREDS`).
pub const CLAUSE_MAX_PREDS: usize = 16;

/// Predicate operator mirroring `SiftPredOp` in `src/agg/filter/eval.h`.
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
    pub const fn as_simd_cmp(self) -> Option<simd_agg::CmpOp> {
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
    pub const fn cmp_i64(col: usize, op: PredOp, val: i64) -> Self {
        Self {
            op,
            group: 0,
            col,
            rhs: PredConst::Int(val),
            may_raise: false,
        }
    }

    pub const fn cmp_f64(col: usize, op: PredOp, val: f64) -> Self {
        Self {
            op,
            group: 0,
            col,
            rhs: PredConst::F64(val),
            may_raise: false,
        }
    }

    pub const fn cmp_i128(col: usize, op: PredOp, val: i128) -> Self {
        Self {
            op,
            group: 0,
            col,
            rhs: PredConst::I128(val),
            may_raise: false,
        }
    }

    pub fn cmp_str(col: usize, op: PredOp, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            op,
            group: 0,
            col,
            rhs: PredConst::Str(bytes.into()),
            may_raise: false,
        }
    }

    pub const fn in_set(col: usize, set: InSet) -> Self {
        Self {
            op: PredOp::In,
            group: 0,
            col,
            rhs: PredConst::InSet(set),
            may_raise: false,
        }
    }

    pub const fn not_in_set(col: usize, set: InSet) -> Self {
        Self {
            op: PredOp::NotIn,
            group: 0,
            col,
            rhs: PredConst::InSet(set),
            may_raise: false,
        }
    }

    pub const fn is_null(col: usize) -> Self {
        Self {
            op: PredOp::IsNull,
            group: 0,
            col,
            rhs: PredConst::None,
            may_raise: false,
        }
    }

    pub const fn not_null(col: usize) -> Self {
        Self {
            op: PredOp::NotNull,
            group: 0,
            col,
            rhs: PredConst::None,
            may_raise: false,
        }
    }

    pub fn like(col: usize, pattern: &str) -> Result<Self, SiftError> {
        Ok(Self {
            op: PredOp::Like,
            group: 0,
            col,
            rhs: PredConst::Like(LikePattern::compile_like(pattern)?),
            may_raise: false,
        })
    }

    pub fn ilike(col: usize, pattern: &str) -> Result<Self, SiftError> {
        Ok(Self {
            op: PredOp::ILike,
            group: 0,
            col,
            rhs: PredConst::Like(LikePattern::compile_ilike(pattern)?),
            may_raise: false,
        })
    }

    #[inline]
    pub const fn in_or_group(mut self, group: u32) -> Self {
        self.group = group;
        self
    }

    #[inline]
    pub const fn with_may_raise(mut self, may_raise: bool) -> Self {
        self.may_raise = may_raise;
        self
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

    #[inline]
    pub fn has_raising_pred(&self) -> bool {
        self.preds.iter().any(|p| p.may_raise)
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

    /// Evaluates the clause over `BatchCol` slots, refusing any `ElidedByZoneProof`
    /// column read by the clause with an invariant error.
    pub fn eval_batch_cols(
        &self,
        cols: &[BatchCol<'_>],
        n_raw: u16,
        active: Option<&BitMask2048>,
    ) -> Result<BitMask2048, SiftError> {
        let mut ready = Vec::with_capacity(cols.len());
        for (idx, bc) in cols.iter().enumerate() {
            if self.reads(idx) {
                ready.push(*bc.require_ready()?);
            } else if let Some(v) = bc.as_ready() {
                ready.push(*v);
            } else {
                ready.push(ColVec::all_valid(
                    ColData::Const(crate::vec::ConstVal::Null),
                    0,
                ));
            }
        }
        Ok(self.eval(&ready, n_raw, active))
    }

    /// Computes the exact bitmask of rows in `active` that reach predicate `pred_idx`
    /// under PostgreSQL's left-to-right 3VL evaluation order (`sift_clause_pred_reach`):
    /// - All preceding conjuncts and preceding OR groups must be `TRUE`.
    /// - All preceding arms of `pred_idx`'s own OR group must be `NOT TRUE` (`FALSE` or `NULL`).
    pub fn pred_reach(
        &self,
        pred_idx: usize,
        cols: &[ColVec<'_>],
        n_raw: u16,
        active: Option<&BitMask2048>,
    ) -> BitMask2048 {
        clause_pred_reach(self, pred_idx, cols, n_raw, active)
    }
}

/// Free-function alias for [`FilterClause::pred_reach`] (`sift_clause_pred_reach`).
pub fn clause_pred_reach(
    clause: &FilterClause,
    pred_idx: usize,
    cols: &[ColVec<'_>],
    n_raw: u16,
    active: Option<&BitMask2048>,
) -> BitMask2048 {
    let n = n_raw.min(VEC_LEN as u16);
    if pred_idx >= clause.preds.len() {
        return BitMask2048::ZERO;
    }
    let nw = vec_word_count(n);
    let mut group_start = pred_idx;
    let grp = clause.preds[pred_idx].group;
    if grp != 0 {
        while group_start > 0 && clause.preds[group_start - 1].group == grp {
            group_start -= 1;
        }
    }

    let mut out = if group_start == 0 {
        init_active_mask(n, active)
    } else {
        eval_pred_slice(&clause.preds[..group_start], cols, n, active)
    };

    if group_start < pred_idx {
        let or_true = eval_pred_slice(&clause.preds[group_start..pred_idx], cols, n, Some(&out));
        for w in 0..nw {
            out.words[w] &= !or_true.words[w];
        }
        out.mask_tail(n);
    }
    out
}

/// First row and predicate that would raise an error under PostgreSQL's
/// row-major left-to-right 3VL short-circuit semantics.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FirstRaise {
    pub row: u16,
    pub pred_idx: usize,
    pub col: usize,
}

/// Checks per-column `raise_masks` against `clause` using exact `clause_pred_reach()`,
/// returning the earliest `(row, pred_idx)` that actually reaches a raising predicate.
///
/// Short-circuited rows (eliminated by an earlier `FALSE`/`NULL` conjunct or an earlier
/// `TRUE` OR arm) are excluded and never trigger a raise.
pub fn check_clause_raises(
    clause: &FilterClause,
    cols: &[ColVec<'_>],
    col_raise_masks: &[Option<&BitMask2048>],
    n_raw: u16,
    active: Option<&BitMask2048>,
) -> Option<FirstRaise> {
    let n = n_raw.min(VEC_LEN as u16);
    let mut best: Option<FirstRaise> = None;

    for (pred_idx, pred) in clause.preds.iter().enumerate() {
        let Some(raise_mask) = col_raise_masks.get(pred.col).and_then(|&m| m) else {
            continue;
        };
        if raise_mask.is_empty() {
            continue;
        }
        let mut reached = clause_pred_reach(clause, pred_idx, cols, n, active);
        if reached.bitand_assign(raise_mask, n) == 0 {
            continue;
        }
        if let Some(row) = reached.iter_ones(n).next() {
            let better = match best {
                None => true,
                Some(prev) => row < prev.row,
            };
            if better {
                best = Some(FirstRaise {
                    row,
                    pred_idx,
                    col: pred.col,
                });
            }
        }
    }
    best
}

/// Unions rows of `active` passing any clause in `gates`, copying `active` directly
/// if `gates` intersects `all_true` (`sift_clause_union_rows`).
pub fn clause_union_rows(
    clauses: &[FilterClause],
    cols: &[ColVec<'_>],
    n_raw: u16,
    active: &BitMask2048,
    mut gates: u64,
    all_true: FilterProofMask,
) -> BitMask2048 {
    let n = n_raw.min(VEC_LEN as u16);
    if all_true.intersects(gates) {
        let mut copy = *active;
        copy.mask_tail(n);
        return copy;
    }
    let nw = vec_word_count(n);
    let mut out = BitMask2048::ZERO;
    while gates != 0 {
        let idx = gates.trailing_zeros() as usize;
        gates &= gates - 1;
        if let Some(clause) = clauses.get(idx) {
            let bits = clause.eval(cols, n, Some(active));
            for w in 0..nw {
                out.words[w] |= bits.words[w] & active.words[w];
            }
        }
    }
    out.mask_tail(n);
    out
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
