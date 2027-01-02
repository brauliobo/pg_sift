use crate::abi::vec::{SVEC_BOOL, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::views::{BatchColumns, VecView};
use core::cmp::Ordering;
use core::ffi::c_int;
use core::mem::{offset_of, size_of};
use sift_abi::HostMemCtx;
use sift_agg_exec::filter::{
    ScalarCol, cmp_i64, eval_dict32_lut_mask, eval_null_pred_mask, eval_scalar_cmp_mask, init_active_mask,
    intersect_mask_live, mark_all_valid_rows, op_holds,
};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_CLAUSE_MAX_PREDS;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::hash::hash_bytes;
use sift_pg_base::pg::mem::alloc_typed_in;
use sift_pg_core::shred::{CSiftLikeNeedle, SiftLikeShape};
use sift_simd::agg::f8_cmp;
use sift_vec::{VEC_LEN, VEC_WORDS};
const FILTER_SPO_EQ: u32 = 0;
use sift_pg_base::abi::consts::{SPO_GT, SPO_NE};
const FILTER_SPO_GE: u32 = 5;
use sift_abi::agg::{SPO_LIKE, SPO_NOT_IN};
use sift_pg_base::abi::consts::{SPK_F64, SPK_INT, SPK_STR, SPO_IN, SPO_IS_NULL, SPO_NOT_NULL};
const SPK_NUM: u32 = 3;
const SPK_WIDE: u32 = 4;
/// C-ABI mirror of `SiftPredStr` (`src/agg/filter/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPredStr {
    pub bytes: *const u8,
    pub len: u32,
}
impl CSiftPredStr {
    /// # Safety
    /// The string stays readable and unchanged for `'a`.
    fn as_slice<'a>(self) -> &'a [u8] {
        unsafe { opt_slice(self.bytes, self.len as usize) }
    }
}
/// C-ABI mirror of `SiftPredValue` (`src/agg/filter/ffi.h`, size 16, align 8).
#[repr(C)]
#[derive(Copy, Clone)]
pub union CSiftPredValue {
    pub i: i64,
    pub f: f64,
    pub s: CSiftPredStr,
    pub num: usize,
    pub wide_raw: [u64; 2],
}
impl core::fmt::Debug for CSiftPredValue {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let raw = unsafe { self.wide_raw };
        write!(f, "CSiftPredValue({raw:?})")
    }
}
impl CSiftPredValue {
    #[inline]
    fn as_i128(&self) -> i128 {
        let [lo, hi] = unsafe { self.wide_raw };
        i128::from(lo) | (i128::from(hi as i64) << 64)
    }
}
/// C-ABI mirror of `SiftInSet` (`src/agg/filter/ffi.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftInSet {
    pub kind: u32,
    pub n: u32,
    pub values: *mut CSiftPredValue,
    pub lookup: *mut u32,
    pub mask: u32,
    pub empty: bool,
    pub has_null: bool,
    pub has_nan: bool,
}
/// C-ABI mirror of `SiftPred` (`src/agg/filter/ffi.h`, size 128).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPred {
    pub op: u32,
    pub kind: u32,
    pub group: c_int,
    pub vec: c_int,
    pub i: i64,
    pub f: f64,
    pub s: CSiftPredStr,
    pub like: SiftLikeShape,
    pub needle: CSiftLikeNeedle,
    pub set: CSiftInSet,
    pub empty_array: bool,
}
sift_pg_base::from_zeros!(CSiftPred);
/// C-ABI mirror of `SiftClause` (`src/agg/filter/ffi.h`, size 2056).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftClause {
    pub npred: c_int,
    pub pred: [CSiftPred; SIFT_CLAUSE_MAX_PREDS],
}
sift_pg_base::from_zeros!(CSiftClause);
use self::f8_cmp as cmp_f64_i32;
use crate::abi::host_shims::{sift_host_numeric_cmp, sift_host_numeric_hash};
#[inline]
fn pred_value(v: &VecView<'_>, r: usize, kind: u32) -> CSiftPredValue {
    match kind {
        SPK_F64 => CSiftPredValue { f: v.f64s()[r] },
        SPK_WIDE => CSiftPredValue { wide_raw: v.wide_raws()[r] },
        SPK_NUM => CSiftPredValue { num: v.usizes()[r] },
        SPK_STR => {
            let bytes = v.str_at(r);
            CSiftPredValue { s: CSiftPredStr { bytes: bytes.as_ptr(), len: bytes.len() as u32 } }
        }
        _ => CSiftPredValue { i: v.int_at(r) },
    }
}
fn value_cmp(kind: u32, x: &CSiftPredValue, y: &CSiftPredValue) -> Result<i32, SiftError> {
    // SAFETY: `x` and `y` hold active union variants matching `kind`.
    unsafe {
        match kind {
            SPK_INT => Ok(cmp_i64(x.i, y.i)),
            SPK_F64 => Ok(cmp_f64_i32(x.f, y.f)),
            SPK_WIDE => {
                let a = x.as_i128();
                let b = y.as_i128();
                Ok(i32::from(a > b) - i32::from(a < b))
            }
            SPK_NUM => sift_host_numeric_cmp(x.num, y.num),
            _ => {
                let (xs, ys) = (x.s, y.s);
                if xs.len != ys.len {
                    return Ok(cmp_i64(i64::from(xs.len), i64::from(ys.len)));
                }
                if xs.len == 0 {
                    return Ok(0);
                }
                let (xb, yb) = (xs.as_slice(), ys.as_slice());
                Ok(match xb.cmp(yb) {
                    Ordering::Less => -1,
                    Ordering::Equal => 0,
                    Ordering::Greater => 1,
                })
            }
        }
    }
}
fn value_hash(kind: u32, v: &CSiftPredValue) -> Result<u32, SiftError> {
    // SAFETY: `v` holds the active union variant matching `kind`.
    unsafe {
        match kind {
            SPK_INT => {
                let b = v.i.to_ne_bytes();
                Ok(hash_bytes(&b))
            }
            SPK_WIDE => {
                let raw = v.wide_raw;
                let mut b = [0u8; 16];
                b[0..8].copy_from_slice(&raw[0].to_ne_bytes());
                b[8..16].copy_from_slice(&raw[1].to_ne_bytes());
                Ok(hash_bytes(&b))
            }
            SPK_NUM => sift_host_numeric_hash(v.num),
            SPK_F64 => {
                let mut f = v.f;
                if f.is_nan() {
                    return Ok(0);
                }
                if f == 0.0 {
                    f = 0.0;
                }
                let b = f.to_ne_bytes();
                Ok(hash_bytes(&b))
            }
            _ => {
                let s = v.s;
                Ok(hash_bytes(s.as_slice()))
            }
        }
    }
}
fn sort_in_set_values(
    vals: &mut [CSiftPredValue],
    cmp: impl Fn(&CSiftPredValue, &CSiftPredValue) -> Result<i32, SiftError>,
) -> Result<(), SiftError> {
    let mut err: Option<SiftError> = None;
    vals.sort_by(|a, b| {
        if err.is_some() {
            return Ordering::Equal;
        }
        match cmp(a, b) {
            Ok(c) => c.cmp(&0),
            Err(e) => {
                err = Some(e);
                Ordering::Equal
            }
        }
    });
    err.map_or(Ok(()), Err)
}
fn fill_in_set_lookup(
    vals: &[CSiftPredValue],
    lookup: &mut [u32],
    mask: u32,
    cmp: impl Fn(&CSiftPredValue, &CSiftPredValue) -> Result<i32, SiftError>,
    hash: impl Fn(&CSiftPredValue) -> Result<u32, SiftError>,
) -> Result<(), SiftError> {
    for (i, val) in vals.iter().enumerate() {
        let mut slot = hash(val)? & mask;
        while let Some(&entry) = lookup.get(slot as usize) {
            if entry == 0 {
                break;
            }
            if let Some(existing) = vals.get((entry - 1) as usize)
                && cmp(val, existing)? == 0
            {
                break;
            }
            slot = (slot + 1) & mask;
        }
        if let Some(dst) = lookup.get_mut(slot as usize) {
            *dst = (i as u32) + 1;
        }
    }
    Ok(())
}
fn in_set_has_with(
    vals: &[CSiftPredValue],
    lookup: Option<(&[u32], u32)>,
    value: &CSiftPredValue,
    cmp: impl Fn(&CSiftPredValue, &CSiftPredValue) -> Result<i32, SiftError>,
    hash: impl Fn(&CSiftPredValue) -> Result<u32, SiftError>,
) -> Result<bool, SiftError> {
    if vals.is_empty() {
        return Ok(false);
    }
    if let Some((lookup, mask)) = lookup {
        let mut slot = hash(value)? & mask;
        while lookup[slot as usize] != 0 {
            let cand = &vals[(lookup[slot as usize] - 1) as usize];
            if cmp(value, cand)? == 0 {
                return Ok(true);
            }
            slot = (slot + 1) & mask;
        }
        return Ok(false);
    }
    let mut err: Option<SiftError> = None;
    let found = vals
        .binary_search_by(|cand| {
            if err.is_some() {
                return Ordering::Equal;
            }
            match cmp(cand, value) {
                Ok(c) => c.cmp(&0),
                Err(e) => {
                    err = Some(e);
                    Ordering::Equal
                }
            }
        })
        .is_ok();
    if let Some(e) = err {
        return Err(e);
    }
    Ok(found)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_in_set_build(set: *mut CSiftInSet, cx: *mut HostMemCtx) {
    unsafe {
        let result = (|| -> Result<(), sift_host::SiftError> {
            let s = &mut *set;
            let n = s.n as usize;
            if n == 0 || s.values.is_null() {
                return Ok(());
            }
            let vals = crate::guard::opt_slice_mut(s.values, n);
            let kind = s.kind;
            if n <= 16 {
                if n > 1 {
                    sort_in_set_values(vals, |a, b| value_cmp(kind, a, b))?;
                }
                return Ok(());
            }
            let mut cap = 32u32;
            while (cap as usize) < n * 2 {
                cap <<= 1;
            }
            s.mask = cap - 1;
            let lookup_p = alloc_typed_in::<u32>(cx, cap as usize, true)?;
            s.lookup = lookup_p;
            let lookup = crate::guard::opt_slice_mut(lookup_p, cap as usize);
            fill_in_set_lookup(vals, lookup, s.mask, |a, b| value_cmp(kind, a, b), |v| value_hash(kind, v))
        })();
        sift_pg_base::pg::error::callback_result(result)
    }
}
fn in_set_has(s: &CSiftInSet, value: &CSiftPredValue) -> Result<bool, SiftError> {
    // SAFETY: `s.values` holds `s.n` entries and `s.lookup`, when non-null, holds `s.mask + 1` entries.
    unsafe {
        let n = s.n as usize;
        if n == 0 || s.values.is_null() {
            return Ok(false);
        }
        let vals = crate::guard::opt_slice(s.values, n);
        let kind = s.kind;
        let lookup = (!s.lookup.is_null()).then(|| (crate::guard::opt_slice(s.lookup, (s.mask as usize) + 1), s.mask));
        in_set_has_with(vals, lookup, value, |a, b| value_cmp(kind, a, b), |v| value_hash(kind, v))
    }
}
pub fn sift_in_set_has_row(s: &CSiftInSet, vec: &CSiftVec, r: u32) -> Result<bool, SiftError> {
    let idx = r as usize;
    // SAFETY: `r` is within the valid row range of `vec`.
    let vv = VecView::with_len(vec, idx + 1);
    let val = pred_value(&vv, idx, s.kind);
    in_set_has(s, &val)
}
fn pred_holds(
    p: &CSiftPred,
    v: &VecView<'_>,
    r: usize,
    text_matches: impl FnOnce(&[u8]) -> bool,
) -> Result<bool, SiftError> {
    let nan = v.is_nan(r);
    let valid = v.is_valid(r);
    if p.op == SPO_IS_NULL || p.op == SPO_NOT_NULL {
        return Ok((valid || nan) == (p.op == SPO_NOT_NULL));
    }
    if p.op == SPO_IN || p.op == SPO_NOT_IN {
        if p.empty_array {
            return Ok(p.op == SPO_NOT_IN);
        }
        if !(valid || nan) {
            return Ok(false);
        }
        let hit = if nan {
            p.set.has_nan
        } else {
            let val = pred_value(v, r, p.set.kind);
            in_set_has(&p.set, &val)?
        };
        return Ok(hit != (p.op == SPO_NOT_IN));
    }
    if nan {
        return Ok(matches!(p.op, SPO_NE | SPO_GT | FILTER_SPO_GE));
    }
    if !valid {
        return Ok(false);
    }
    if p.kind == SPK_INT {
        return Ok(op_holds(p.op, cmp_i64(v.int_at(r), p.i)));
    }
    if p.kind == SPK_F64 {
        return Ok(op_holds(p.op, cmp_f64_i32(v.f64s()[r], p.f)));
    }
    Ok(text_matches(v.str_at(r)))
}
pub fn sift_clause_reads(c: &CSiftClause, vec: c_int) -> bool {
    c.predicates().iter().any(|p| p.vec == vec)
}
impl CSiftClause {
    pub fn predicates(&self) -> &[CSiftPred] {
        &self.pred[..(self.npred.max(0) as usize).min(self.pred.len())]
    }
}
#[inline]
fn eval_dict32_fast(
    p: &CSiftPred,
    v: &VecView<'_>,
    words: usize,
    out: &[u64; VEC_WORDS],
    any: &mut [u64; VEC_WORDS],
    neg: bool,
    is_set: bool,
) -> Result<bool, SiftError> {
    let Some(dict) = v.dict() else {
        return Ok(false);
    };
    let valid = v.valid();
    let codes = v.u32s();
    let dn = dict.len();
    if dn == 0 {
        if neg {
            mark_all_valid_rows(words, v.raw().all_valid, valid, out, any);
        }
        return Ok(true);
    }
    if dn > 4096 {
        return Ok(false);
    }
    let mut lut = [0u8; 4096];
    let mut matches = 0usize;
    let target = if !is_set && p.s.len > 0 { p.s.as_slice() } else { &[] };
    for (c, slot) in lut.iter_mut().enumerate().take(dn) {
        let bytes = dict.entry(c);
        let hit = if is_set {
            let pv = CSiftPredValue { s: CSiftPredStr { bytes: bytes.as_ptr(), len: bytes.len() as u32 } };
            in_set_has(&p.set, &pv)?
        } else {
            bytes == target
        };
        if hit {
            *slot = 1;
            matches += 1;
        }
    }
    if matches == 0 || matches == dn {
        if (matches == dn) != neg {
            mark_all_valid_rows(words, v.raw().all_valid, valid, out, any);
        }
        return Ok(true);
    }
    eval_dict32_lut_mask(words, v.raw().all_valid, valid, codes, &lut[..dn], neg, out, any);
    Ok(true)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_clause_eval(
    c: *const CSiftClause,
    vecs: *const *mut CSiftVec,
    n_raw: u32,
    active: *const u64,
    out: *mut u64,
) {
    unsafe {
        let rows = (n_raw as usize).min(VEC_LEN);
        let act = (!active.is_null()).then(|| opt_slice(active, rows.div_ceil(64)));
        let preds = (*c).predicates();
        let nvecs = preds.iter().map(|p| p.vec).max().map_or(0, |m| (m + 1).max(0) as usize);
        let vecs_s = opt_slice(vecs, nvecs);
        let res = evaluate(preds, rows, act, |i| {
            let v = *vecs_s.get(i).ok_or_else(|| SiftError::invariant("missing clause vector"))?;
            Ok(VecView::with_len(&*v, rows))
        });
        sift_pg_base::pg::error::callback_result(res.map(|bits| {
            crate::guard::opt_slice_mut(out, VEC_WORDS).copy_from_slice(&bits);
        }));
    }
}

fn evaluate<'a>(
    preds: &[CSiftPred],
    rows: usize,
    active: Option<&[u64]>,
    column: impl Fn(usize) -> Result<VecView<'a>, SiftError>,
) -> Result<[u64; VEC_WORDS], SiftError> {
    let mut res = [0; VEC_WORDS];
    let words = init_active_mask(rows, active, &mut res);
    for group_preds in preds.chunk_by(|a, b| a.group != 0 && a.group == b.group) {
        let mut any = [0u64; VEC_WORDS];
        for p in group_preds {
            let v = column(p.vec as usize)?;
            let (valid, nan) = (v.valid(), v.nan());
            if p.op == SPO_IS_NULL || p.op == SPO_NOT_NULL {
                eval_null_pred_mask(words, v.raw().all_valid, valid, nan, p.op == SPO_NOT_NULL, &res, &mut any);
            } else if nan.is_none()
                && p.kind == SPK_STR
                && v.ty() == SVEC_DICT32
                && matches!(p.op, FILTER_SPO_EQ | SPO_NE | SPO_IN | SPO_NOT_IN)
                && !(matches!(p.op, SPO_IN | SPO_NOT_IN) && p.empty_array)
                && eval_dict32_fast(
                    p,
                    &v,
                    words,
                    &res,
                    &mut any,
                    matches!(p.op, SPO_NE | SPO_NOT_IN),
                    matches!(p.op, SPO_IN | SPO_NOT_IN),
                )?
            {
            } else if nan.is_none()
                && p.op <= FILTER_SPO_GE
                && ((p.kind == SPK_INT && matches!(v.ty(), SVEC_I32 | SVEC_I64 | SVEC_NUM64 | SVEC_BOOL))
                    || (p.kind == SPK_F64 && v.ty() == SVEC_F64))
            {
                let col = match v.ty() {
                    SVEC_I32 => ScalarCol::I32(v.i32s()),
                    SVEC_I64 | SVEC_NUM64 => ScalarCol::I64(v.i64s()),
                    SVEC_BOOL => ScalarCol::Bool(v.u8s()),
                    _ => ScalarCol::F64(v.f64s()),
                };
                eval_scalar_cmp_mask(words, v.raw().all_valid, valid, col, p.op, p.i, p.f, &res, &mut any);
            } else {
                let needle = (p.op == SPO_LIKE).then(|| p.needle.view());
                let text_matches = |bytes: &[u8]| {
                    if let Some(nd) = &needle {
                        return nd.shape_holds(p.like, bytes);
                    }
                    let eq = bytes.len() == p.s.len as usize && bytes == p.s.as_slice();
                    eq == (p.op == FILTER_SPO_EQ)
                };
                for (w, (&rw, aw)) in res.iter().zip(any.iter_mut()).take(words).enumerate() {
                    let mut rows = rw & !*aw;
                    while rows != 0 {
                        let bit = rows.trailing_zeros() as usize;
                        rows &= rows - 1;
                        if pred_holds(p, &v, 64 * w + bit, text_matches)? {
                            *aw |= 1u64 << bit;
                        }
                    }
                }
            }
        }
        if !intersect_mask_live(words, &mut res, &any) {
            break;
        }
    }
    Ok(res)
}

#[derive(Debug)]
pub struct FilterBatch<'a> {
    clauses: &'a [CSiftClause],
    columns: BatchColumns<'a>,
    rows: usize,
    active: &'a [u64; VEC_WORDS],
}

impl<'a> FilterBatch<'a> {
    /// # Safety
    /// Predicate payloads and present columns must remain readable for the batch.
    pub unsafe fn new(
        clauses: &'a [CSiftClause],
        columns: &'a [*mut CSiftVec],
        batch: &'a crate::CSiftBatchSel,
    ) -> Self {
        let rows = usize::from(batch.n_raw).min(VEC_LEN);
        // SAFETY: the caller retains all present columns for the batch.
        let columns = unsafe { BatchColumns::new(columns, rows) };
        Self { clauses, columns, rows, active: &batch.mask }
    }

    pub fn clauses(&self) -> impl Iterator<Item = FilterClause<'_>> {
        self.clauses.iter().map(|c| FilterClause { predicates: c.predicates(), batch: self })
    }

    pub fn union_rows(&self, gates: u64, all_true: u64) -> Result<[u64; VEC_WORDS], SiftError> {
        union_rows(self.active, gates, all_true, |i| {
            let clause = self.clauses.get(i).ok_or_else(|| SiftError::invariant("invalid filter gate"))?;
            evaluate(clause.predicates(), self.rows, None, |j| self.columns.column(j))
        })
    }
}

#[derive(Debug)]
pub struct FilterClause<'a> {
    predicates: &'a [CSiftPred],
    batch: &'a FilterBatch<'a>,
}

impl FilterClause<'_> {
    pub fn inputs(&self) -> impl Iterator<Item = (usize, c_int)> + '_ {
        self.predicates.iter().enumerate().map(|(i, p)| (i, p.vec))
    }

    pub fn matches(&self) -> Result<[u64; VEC_WORDS], SiftError> {
        evaluate(self.predicates, self.batch.rows, Some(self.batch.active), |i| self.batch.columns.column(i))
    }

    pub fn reach(&self, idx: usize) -> Result<[u64; VEC_WORDS], SiftError> {
        let pred = self.predicates.get(idx).ok_or_else(|| SiftError::invariant("invalid filter predicate"))?;
        let mut start = idx;
        while pred.group != 0 && start > 0 && self.predicates[start - 1].group == pred.group {
            start -= 1;
        }
        let column = |i| self.batch.columns.column(i);
        let mut live = evaluate(&self.predicates[..start], self.batch.rows, Some(self.batch.active), column)?;
        if start < idx {
            let matched = evaluate(&self.predicates[start..idx], self.batch.rows, Some(&live), column)?;
            for (word, hit) in live.iter_mut().zip(matched).take(self.batch.rows.div_ceil(64)) {
                *word &= !hit;
            }
        }
        Ok(live)
    }
}
fn union_rows<E>(
    active: &[u64; VEC_WORDS],
    mut gates: u64,
    all_true: u64,
    evaluate_gate: impl Fn(usize) -> Result<[u64; VEC_WORDS], E>,
) -> Result<[u64; VEC_WORDS], E> {
    if gates & all_true != 0 {
        return Ok(*active);
    }
    let mut dst = [0; VEC_WORDS];
    while gates != 0 {
        let ci = gates.trailing_zeros() as usize;
        gates &= gates - 1;
        let bits = evaluate_gate(ci)?;
        for w in 0..VEC_WORDS {
            dst[w] |= bits[w] & active[w];
        }
    }
    Ok(dst)
}

pub unsafe extern "C" fn sift_clause_union_rows(
    clauses: *const CSiftClause,
    vecs: *const *mut CSiftVec,
    n_raw: u32,
    active: *const u64,
    gates: u64,
    all_true: u64,
    out: *mut u64,
) {
    unsafe {
        let nclauses = (64 - (gates & !all_true).leading_zeros()) as usize;
        let clauses_s = opt_slice(clauses, nclauses);
        let Ok(result) = union_rows(&*active.cast::<[u64; VEC_WORDS]>(), gates, all_true, |i| {
            let mut bits = [0; VEC_WORDS];
            sift_clause_eval(&clauses_s[i], vecs, n_raw, core::ptr::null(), bits.as_mut_ptr());
            Ok::<_, core::convert::Infallible>(bits)
        });
        crate::guard::opt_slice_mut(out, VEC_WORDS).copy_from_slice(&result);
    }
}
const _: () = {
    assert!(size_of::<CSiftPredValue>() == 16);
    assert!(size_of::<CSiftInSet>() == 32);
    assert!(size_of::<CSiftPred>() == 128);
    assert!(offset_of!(CSiftPred, needle) == 56);
    assert!(offset_of!(CSiftPred, set) == 88);
    assert!(offset_of!(CSiftPred, empty_array) == 120);
    assert!(size_of::<CSiftClause>() == 2056);
};

#[test]
fn numeric_cmp_and_hash_errors_are_propagated() {
    let mut small = [CSiftPredValue { i: 1 }, CSiftPredValue { i: 2 }];
    assert!(sort_in_set_values(&mut small, |_, _| Err(SiftError::canceled())).is_err());
    assert!(
        in_set_has_with(&small, None, &CSiftPredValue { i: 99 }, |_, _| Err(SiftError::canceled()), |_| Ok(0)).is_err()
    );

    let large: Vec<CSiftPredValue> = (0..20).map(|i| CSiftPredValue { i }).collect();
    let mut lookup = vec![0u32; 64];
    assert!(fill_in_set_lookup(&large, &mut lookup, 63, |_, _| Ok(0), |_| Err(SiftError::canceled())).is_err());
    assert!(fill_in_set_lookup(&large, &mut lookup, 63, |_, _| Ok(1), |_| Ok(5)).is_ok());
    assert!(
        in_set_has_with(
            &large,
            Some((&lookup, 63)),
            &CSiftPredValue { i: 5 },
            |_, _| Err(SiftError::canceled()),
            |_| Ok(5),
        )
        .is_err()
    );
    assert!(
        in_set_has_with(
            &large,
            Some((&lookup, 63)),
            &CSiftPredValue { i: 5 },
            |_, _| Ok(0),
            |_| Err(SiftError::canceled()),
        )
        .is_err()
    );
}
