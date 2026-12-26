//! Live C-ABI exports for `src/agg/filter/eval.h`, replacing `src/agg/filter/eval.c` (602 LOC).
//!
//! Backed by `sift_vec::float_ord::cmp_f64_pg` and `crate::shred::sift_like_shape_holds`.
//! PG `SPK_NUM` numeric comparison/hashing calls `SIFT_HOST_TRY`-wrapped trampolines in
//! `src/host_pg/agg_exec_shells.c` (zero `siglongjmp` across Rust frames).

use core::cmp::Ordering;
use core::ffi::c_int;
use core::mem::{offset_of, size_of};
use core::slice;

use sift_abi::HostMemCtx;
use sift_agg_exec::filter_ops::{
    ScalarCol, cmp_i64, eval_dict32_lut_mask, eval_null_pred_mask, eval_scalar_cmp_mask,
    init_active_mask, intersect_mask_live, mark_all_valid_rows, op_holds,
};
use sift_simd::agg::f8_cmp;
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::abi::vec::{
    CSiftStrView, SVEC_BOOL, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, host_alloc_in,
};
use crate::c_host::sift_host_hash_bytes;
use crate::shared::exec_abi_vec::CSiftVec;
use sift_pg_core::shred::sift_like_shape_holds;
use sift_pg_core::shred::{SiftLikeNeedle, SiftLikeShape};

use crate::abi::vec::CSiftGranuleDict;

use sift_pg_base::abi::consts::SIFT_CLAUSE_MAX_PREDS;

// `SiftPredOp` (`src/agg/filter/eval.h`).
const FILTER_SPO_EQ: u32 = 0;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SPO_GT;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SPO_NE;
const FILTER_SPO_GE: u32 = 5;
use sift_abi::agg::SPO_LIKE;
use sift_abi::agg::SPO_NOT_IN;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SPO_IN;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SPO_IS_NULL;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SPO_NOT_NULL;

// `SiftPredKind` (`src/agg/filter/eval.h`).
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SPK_F64;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SPK_INT;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SPK_STR;
const SPK_NUM: u32 = 3;
const SPK_WIDE: u32 = 4;

/// C-ABI mirror of `SiftPredStr` (`src/agg/filter/eval.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPredStr {
    pub bytes: *const u8,
    pub len: u32,
}

/// C-ABI mirror of `SiftPredValue` (`src/agg/filter/eval.h`, size 16, align 8).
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
        // SAFETY: debug formatting reads raw words.
        let raw = unsafe { self.wide_raw };
        write!(f, "CSiftPredValue({raw:?})")
    }
}

impl CSiftPredValue {
    #[inline]
    fn as_i128(&self) -> i128 {
        // SAFETY: reads 16-byte little-endian `sift_w128`.
        let [lo, hi] = unsafe { self.wide_raw };
        i128::from(lo) | (i128::from(hi as i64) << 64)
    }
}

/// C-ABI mirror of `SiftInSet` (`src/agg/filter/eval.h`, size 32).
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

/// C-ABI mirror of `SiftPred` (`src/agg/filter/eval.h`, size 128).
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
    pub needle: SiftLikeNeedle,
    pub set: CSiftInSet,
    pub empty_array: bool,
}

/// C-ABI mirror of `SiftClause` (`src/agg/filter/eval.h`, size 2056).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftClause {
    pub npred: c_int,
    pub pred: [CSiftPred; SIFT_CLAUSE_MAX_PREDS],
}

use crate::abi::host_shims::{sift_host_numeric_cmp, sift_host_numeric_hash};

#[inline]
fn cmp_f64_i32(a: f64, b: f64) -> i32 {
    f8_cmp(a, b)
}

#[inline]
unsafe fn str_cell<'a>(v: &CSiftVec, r: usize) -> &'a [u8] {
    if v.r#type == SVEC_DICT32 {
        // SAFETY: `v.dict` is a valid `CSiftGranuleDict` and `v.data` holds `u32` codes.
        unsafe {
            let dict = &*v.dict.cast::<CSiftGranuleDict>();
            let code = *v.data.cast::<u32>().add(r) as usize;
            let off = *dict.off.add(code) as usize;
            let next = *dict.off.add(code + 1) as usize;
            let len = next - off;
            if len == 0 {
                &[]
            } else {
                slice::from_raw_parts(dict.bytes.add(off).cast::<u8>(), len)
            }
        }
    } else {
        // SAFETY: `v.data` holds `CSiftStrView` lanes.
        let sv = unsafe { &*v.data.cast::<CSiftStrView>().add(r) };
        // SAFETY: `sv` bytes are valid.
        unsafe { sv.as_bytes() }
    }
}

#[inline]
unsafe fn pred_value(v: &CSiftVec, r: usize, kind: u32) -> CSiftPredValue {
    match kind {
        SPK_F64 => CSiftPredValue {
            // SAFETY: `v.data` holds `f64` lanes.
            f: unsafe { *v.data.cast::<f64>().add(r) },
        },
        SPK_WIDE => CSiftPredValue {
            // SAFETY: `v.data` holds 16-byte `sift_w128` lanes.
            wide_raw: unsafe { *v.data.cast::<[u64; 2]>().add(r) },
        },
        SPK_NUM => CSiftPredValue {
            // SAFETY: `v.data` holds `Datum` (`usize`) lanes.
            num: unsafe { *v.data.cast::<usize>().add(r) },
        },
        SPK_STR => {
            // SAFETY: extracts string slice for row `r`.
            let bytes = unsafe { str_cell(v, r) };
            CSiftPredValue {
                s: CSiftPredStr {
                    bytes: bytes.as_ptr(),
                    len: bytes.len() as u32,
                },
            }
        }
        _ => CSiftPredValue {
            // SAFETY: reads integer lane as `i64`.
            i: unsafe { v.int_at(r) },
        },
    }
}

unsafe fn value_cmp(kind: u32, x: &CSiftPredValue, y: &CSiftPredValue) -> i32 {
    match kind {
        // SAFETY: `kind == SPK_INT`.
        SPK_INT => cmp_i64(unsafe { x.i }, unsafe { y.i }),
        // SAFETY: `kind == SPK_F64`.
        SPK_F64 => cmp_f64_i32(unsafe { x.f }, unsafe { y.f }),
        SPK_WIDE => {
            let a = x.as_i128();
            let b = y.as_i128();
            i32::from(a > b) - i32::from(a < b)
        }
        SPK_NUM => {
            // SAFETY: `sift_host_numeric_cmp` wraps PG `numeric_cmp` in `SIFT_HOST_TRY`.
            unsafe { sift_host_numeric_cmp(x.num, y.num) }
        }
        _ => {
            // SAFETY: `kind == SPK_STR`.
            let xs = unsafe { x.s };
            // SAFETY: `kind == SPK_STR`.
            let ys = unsafe { y.s };
            if xs.len != ys.len {
                return cmp_i64(i64::from(xs.len), i64::from(ys.len));
            }
            if xs.len == 0 {
                return 0;
            }
            // SAFETY: `xs.bytes` has `xs.len` readable bytes.
            let xb = unsafe { slice::from_raw_parts(xs.bytes, xs.len as usize) };
            // SAFETY: `ys.bytes` has `ys.len` readable bytes.
            let yb = unsafe { slice::from_raw_parts(ys.bytes, ys.len as usize) };
            match xb.cmp(yb) {
                Ordering::Less => -1,
                Ordering::Equal => 0,
                Ordering::Greater => 1,
            }
        }
    }
}

unsafe fn value_hash(kind: u32, v: &CSiftPredValue) -> u32 {
    match kind {
        SPK_INT => {
            // SAFETY: hashes 8 bytes of `v.i`.
            let b = unsafe { v.i }.to_ne_bytes();
            // SAFETY: `sift_host_hash_bytes` is infallible.
            unsafe { sift_host_hash_bytes(b.as_ptr(), 8) }
        }
        SPK_WIDE => {
            // SAFETY: hashes 16 bytes of `v.wide_raw`.
            let raw = unsafe { v.wide_raw };
            let mut b = [0u8; 16];
            b[0..8].copy_from_slice(&raw[0].to_ne_bytes());
            b[8..16].copy_from_slice(&raw[1].to_ne_bytes());
            // SAFETY: `sift_host_hash_bytes` is infallible.
            unsafe { sift_host_hash_bytes(b.as_ptr(), 16) }
        }
        SPK_NUM => {
            // SAFETY: `sift_host_numeric_hash` wraps PG `hash_numeric` in `SIFT_HOST_TRY`.
            unsafe { sift_host_numeric_hash(v.num) }
        }
        SPK_F64 => {
            // SAFETY: `kind == SPK_F64`.
            let mut f = unsafe { v.f };
            if f.is_nan() {
                return 0;
            }
            if f == 0.0 {
                f = 0.0;
            }
            let b = f.to_ne_bytes();
            // SAFETY: `sift_host_hash_bytes` is infallible.
            unsafe { sift_host_hash_bytes(b.as_ptr(), 8) }
        }
        _ => {
            // SAFETY: `kind == SPK_STR`.
            let s = unsafe { v.s };
            // SAFETY: `s.bytes` is valid for `s.len` bytes.
            unsafe { sift_host_hash_bytes(s.bytes, s.len as usize) }
        }
    }
}

/// Builds sorted array or open-addressed lookup table for `SiftInSet` (`sift_in_set_build`).
///
/// # Safety
/// `set` and `cx` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_in_set_build(set: *mut CSiftInSet, cx: *mut HostMemCtx) {
    // SAFETY: `set` is valid.
    let s = unsafe { &mut *set };
    let n = s.n as usize;
    if n == 0 || s.values.is_null() {
        return;
    }
    // SAFETY: `s.values` has `n` elements.
    let vals = unsafe { slice::from_raw_parts_mut(s.values, n) };
    let kind = s.kind;
    if n <= 16 {
        if n > 1 {
            vals.sort_by(|a, b| {
                // SAFETY: `a` and `b` are valid elements of `s.values`.
                match unsafe { value_cmp(kind, a, b) } {
                    c if c < 0 => Ordering::Less,
                    c if c > 0 => Ordering::Greater,
                    _ => Ordering::Equal,
                }
            });
        }
        return;
    }
    let mut cap = 32u32;
    while (cap as usize) < n * 2 {
        cap <<= 1;
    }
    s.mask = cap - 1;
    // SAFETY: allocates zeroed lookup array in `cx` via `SIFT_HOST_TRY`.
    let lookup_p =
        unsafe { host_alloc_in(cx, (cap as usize) * size_of::<u32>(), 8, true) }.cast::<u32>();
    s.lookup = lookup_p;
    if lookup_p.is_null() {
        return;
    }
    // SAFETY: `lookup_p` has `cap` zeroed `u32` entries.
    let lookup = unsafe { slice::from_raw_parts_mut(lookup_p, cap as usize) };
    for (i, val) in vals.iter().enumerate() {
        // SAFETY: `val` is a valid element of `s.values`.
        let mut slot = unsafe { value_hash(kind, val) } & s.mask;
        while lookup[slot as usize] != 0 {
            let existing = &vals[(lookup[slot as usize] - 1) as usize];
            // SAFETY: compares two valid elements of `s.values`.
            if unsafe { value_cmp(kind, val, existing) } == 0 {
                break;
            }
            slot = (slot + 1) & s.mask;
        }
        lookup[slot as usize] = (i as u32) + 1;
    }
}

unsafe fn in_set_has(s: &CSiftInSet, value: &CSiftPredValue) -> bool {
    let n = s.n as usize;
    if n == 0 || s.values.is_null() {
        return false;
    }
    // SAFETY: `s.values` has `n` elements.
    let vals = unsafe { slice::from_raw_parts(s.values, n) };
    let kind = s.kind;
    if !s.lookup.is_null() {
        // SAFETY: `s.lookup` has `s.mask + 1` elements.
        let lookup = unsafe { slice::from_raw_parts(s.lookup, (s.mask as usize) + 1) };
        // SAFETY: hashes probe value.
        let mut slot = unsafe { value_hash(kind, value) } & s.mask;
        while lookup[slot as usize] != 0 {
            let cand = &vals[(lookup[slot as usize] - 1) as usize];
            // SAFETY: compares probe value with set element.
            if unsafe { value_cmp(kind, value, cand) } == 0 {
                return true;
            }
            slot = (slot + 1) & s.mask;
        }
        return false;
    }
    let mut lo = 0usize;
    let mut hi = n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: compares probe value with sorted set element.
        let c = unsafe { value_cmp(kind, value, &vals[mid]) };
        if c == 0 {
            return true;
        }
        if c < 0 {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    false
}

/// Checks whether row `r` of vector `v` is in `set` (`sift_in_set_has_row`).
///
/// # Safety
/// `set` and `v` must be valid pointers, and `r` a valid row of `v`.
pub unsafe extern "C" fn sift_in_set_has_row(
    set: *const CSiftInSet,
    v: *const CSiftVec,
    r: u32,
) -> bool {
    // SAFETY: `set` is valid.
    let s = unsafe { &*set };
    // SAFETY: `v` is valid.
    let vec = unsafe { &*v };
    // SAFETY: reads row `r` value of `vec`.
    let val = unsafe { pred_value(vec, r as usize, s.kind) };
    // SAFETY: probes `s`.
    unsafe { in_set_has(s, &val) }
}

unsafe fn pred_holds(p: &CSiftPred, v: &CSiftVec, r: usize) -> bool {
    let nan = if v.nan.is_null() {
        false
    } else {
        // SAFETY: `v.nan` covers word `r >> 6`.
        ((unsafe { *v.nan.add(r >> 6) } >> (r & 63)) & 1) != 0
    };
    // SAFETY: `r` is a valid row of `v`.
    let valid = unsafe { v.valid_at(r) };
    if p.op == SPO_IS_NULL || p.op == SPO_NOT_NULL {
        return (valid || nan) == (p.op == SPO_NOT_NULL);
    }
    if p.op == SPO_IN || p.op == SPO_NOT_IN {
        if p.empty_array {
            return p.op == SPO_NOT_IN;
        }
        if !(valid || nan) {
            return false;
        }
        let hit = if nan {
            p.set.has_nan
        } else {
            // SAFETY: checks row `r` membership in `p.set`.
            unsafe { sift_in_set_has_row(&p.set, v, r as u32) }
        };
        return hit != (p.op == SPO_NOT_IN);
    }
    if nan {
        return matches!(p.op, SPO_NE | SPO_GT | FILTER_SPO_GE);
    }
    if !valid {
        return false;
    }
    if p.kind == SPK_INT {
        // SAFETY: reads integer lane at row `r`.
        return op_holds(p.op, cmp_i64(unsafe { v.int_at(r) }, p.i));
    }
    if p.kind == SPK_F64 {
        // SAFETY: reads `f64` lane at row `r`.
        let fv = unsafe { *v.data.cast::<f64>().add(r) };
        return op_holds(p.op, cmp_f64_i32(fv, p.f));
    }
    // SAFETY: extracts string bytes at row `r`.
    let bytes = unsafe { str_cell(v, r) };
    if p.op == SPO_LIKE {
        // SAFETY: calls Rust `sift_like_shape_holds` directly (pure, never longjmps).
        return unsafe {
            sift_like_shape_holds(p.like, &p.needle, bytes.as_ptr(), bytes.len() as u32)
        };
    }
    let eq = bytes.len() == p.s.len as usize
        && (bytes.is_empty() || {
            // SAFETY: `p.s.bytes` has `p.s.len` readable bytes.
            let pb = unsafe { slice::from_raw_parts(p.s.bytes, p.s.len as usize) };
            bytes == pb
        });
    eq == (p.op == FILTER_SPO_EQ)
}

/// Checks whether any predicate in `c` reads vector index `vec` (`sift_clause_reads`).
///
/// # Safety
/// `c` must be a valid `CSiftClause` pointer.
pub unsafe fn sift_clause_reads(c: *const CSiftClause, vec: c_int) -> bool {
    // SAFETY: `c` is valid.
    let cl = unsafe { &*c };
    let n = (cl.npred as usize).min(SIFT_CLAUSE_MAX_PREDS);
    cl.pred[..n].iter().any(|p| p.vec == vec)
}

#[inline]
unsafe fn eval_dict32_fast(
    p: &CSiftPred,
    v: &CSiftVec,
    n_rows: usize,
    words: usize,
    out: &[u64; VEC_WORDS],
    any: &mut [u64; VEC_WORDS],
    neg: bool,
    is_set: bool,
) -> bool {
    if v.dict.is_null() {
        return false;
    }
    // SAFETY: `v.dict`, `v.valid`, and `v.data` are valid per caller contract.
    let (dict, valid, codes) = unsafe {
        let dict = &*v.dict.cast::<CSiftGranuleDict>();
        let valid =
            (!v.all_valid && !v.valid.is_null()).then(|| slice::from_raw_parts(v.valid, words));
        let codes = slice::from_raw_parts(v.data.cast::<u32>(), n_rows);
        (dict, valid, codes)
    };
    let dn = dict.n as usize;
    if dn == 0 {
        if neg {
            mark_all_valid_rows(words, v.all_valid, valid, out, any);
        }
        return true;
    }
    if dn > 4096 {
        return false;
    }
    let mut lut = [0u8; 4096];
    let mut matches = 0usize;
    // SAFETY: `dict.off`, `dict.bytes`, and `p.s` cover their declared lengths.
    let (dict_off, dict_bytes, target) = unsafe {
        let off = slice::from_raw_parts(dict.off, dn + 1);
        let total = off[dn] as usize;
        let bytes = if total == 0 || dict.bytes.is_null() {
            &[]
        } else {
            slice::from_raw_parts(dict.bytes.cast::<u8>(), total)
        };
        let target = if !is_set && p.s.len > 0 {
            slice::from_raw_parts(p.s.bytes, p.s.len as usize)
        } else {
            &[]
        };
        (off, bytes, target)
    };
    for (c, slot) in lut.iter_mut().enumerate().take(dn) {
        let bytes = &dict_bytes[dict_off[c] as usize..dict_off[c + 1] as usize];
        let hit = if is_set {
            let pv = CSiftPredValue {
                s: CSiftPredStr {
                    bytes: bytes.as_ptr(),
                    len: bytes.len() as u32,
                },
            };
            // SAFETY: probes `p.set`.
            unsafe { in_set_has(&p.set, &pv) }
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
            mark_all_valid_rows(words, v.all_valid, valid, out, any);
        }
        return true;
    }
    eval_dict32_lut_mask(words, v.all_valid, valid, codes, &lut[..dn], neg, out, any);
    true
}

/// Evaluates `SiftClause` over `n_raw` rows of `vecs` (`sift_clause_eval`).
///
/// # Safety
/// `c`, `vecs`, `active` (when non-null), and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_clause_eval(
    c: *const CSiftClause,
    vecs: *const *mut CSiftVec,
    n_raw: u32,
    active: *const u64,
    out: *mut u64,
) {
    // SAFETY: `c` is valid; `active` (if non-null) covers `words` words.
    let (cl, n_rows, words, mut res) = unsafe {
        let cl = &*c;
        let n_rows = (n_raw as usize).min(VEC_LEN);
        let words = n_rows.div_ceil(64);
        let act = (!active.is_null()).then(|| slice::from_raw_parts(active, words));
        let mut res = [0u64; VEC_WORDS];
        init_active_mask(n_rows, act, &mut res);
        (cl, n_rows, words, res)
    };

    let npred = (cl.npred as usize).min(SIFT_CLAUSE_MAX_PREDS);
    let mut i = 0usize;
    while i < npred {
        let group = cl.pred[i].group;
        let mut any = [0u64; VEC_WORDS];
        loop {
            let p = &cl.pred[i];
            i += 1;
            // SAFETY: `vecs[p.vec]` and its bitmap pointers cover `words` words.
            let (v, valid, nan) = unsafe {
                let v = &*(*vecs.add(p.vec as usize));
                let valid = (!v.all_valid && !v.valid.is_null())
                    .then(|| slice::from_raw_parts(v.valid, words));
                let nan = (!v.nan.is_null()).then(|| slice::from_raw_parts(v.nan, words));
                (v, valid, nan)
            };

            if p.op == SPO_IS_NULL || p.op == SPO_NOT_NULL {
                eval_null_pred_mask(
                    words,
                    v.all_valid,
                    valid,
                    nan,
                    p.op == SPO_NOT_NULL,
                    &res,
                    &mut any,
                );
            } else if nan.is_none()
                && p.kind == SPK_STR
                && v.r#type == SVEC_DICT32
                && matches!(p.op, FILTER_SPO_EQ | SPO_NE | SPO_IN | SPO_NOT_IN)
                && !(matches!(p.op, SPO_IN | SPO_NOT_IN) && p.empty_array)
                // SAFETY: evaluates dict32 LUT fast path.
                && unsafe {
                    eval_dict32_fast(
                        p,
                        v,
                        n_rows,
                        words,
                        &res,
                        &mut any,
                        matches!(p.op, SPO_NE | SPO_NOT_IN),
                        matches!(p.op, SPO_IN | SPO_NOT_IN),
                    )
                }
            {
                // Handled by dict32 LUT fast path.
            } else if nan.is_none()
                && p.op <= FILTER_SPO_GE
                && ((p.kind == SPK_INT
                    && matches!(v.r#type, SVEC_I32 | SVEC_I64 | SVEC_NUM64 | SVEC_BOOL))
                    || (p.kind == SPK_F64 && v.r#type == SVEC_F64))
            {
                // SAFETY: `v.data` holds `n_rows` typed scalar lanes matching `v.r#type`.
                let col = unsafe {
                    match v.r#type {
                        SVEC_I32 => ScalarCol::I32(slice::from_raw_parts(v.data.cast(), n_rows)),
                        SVEC_I64 | SVEC_NUM64 => {
                            ScalarCol::I64(slice::from_raw_parts(v.data.cast(), n_rows))
                        }
                        SVEC_BOOL => ScalarCol::Bool(slice::from_raw_parts(v.data.cast(), n_rows)),
                        _ => ScalarCol::F64(slice::from_raw_parts(v.data.cast(), n_rows)),
                    }
                };
                eval_scalar_cmp_mask(
                    words,
                    v.all_valid,
                    valid,
                    col,
                    p.op,
                    p.i,
                    p.f,
                    &res,
                    &mut any,
                );
            } else {
                for w in 0..words {
                    let mut rows = res[w] & !any[w];
                    while rows != 0 {
                        let bit = rows.trailing_zeros() as usize;
                        rows &= rows - 1;
                        // SAFETY: evaluates predicate on row `64*w + bit`.
                        if unsafe { pred_holds(p, v, 64 * w + bit) } {
                            any[w] |= 1u64 << bit;
                        }
                    }
                }
            }

            if !(group != 0 && i < npred && cl.pred[i].group == group) {
                break;
            }
        }
        if !intersect_mask_live(words, &mut res, &any) {
            break;
        }
    }

    // SAFETY: `out` has `VEC_WORDS` writable `u64`s.
    unsafe { slice::from_raw_parts_mut(out, VEC_WORDS) }.copy_from_slice(&res);
}

/// Computes rows of `active` reaching predicate `idx` of `c` in left-to-right order (`sift_clause_pred_reach`).
///
/// # Safety
/// `c`, `vecs`, `active` (when non-null), and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_clause_pred_reach(
    c: *const CSiftClause,
    idx: c_int,
    vecs: *const *mut CSiftVec,
    n_raw: u32,
    active: *const u64,
    out: *mut u64,
) {
    // SAFETY: `c` is valid.
    let cl = unsafe { &*c };
    let n_rows = (n_raw as usize).min(VEC_LEN);
    let words = n_rows.div_ceil(64);
    let idx_u = idx as usize;
    let mut group_start = idx_u;
    if cl.pred[idx_u].group != 0 {
        while group_start > 0 && cl.pred[group_start - 1].group == cl.pred[idx_u].group {
            group_start -= 1;
        }
    }
    if group_start == 0 {
        // SAFETY: `out` has `VEC_WORDS` writable `u64`s and `active` (if non-null) has `words`.
        unsafe {
            let act = (!active.is_null()).then(|| slice::from_raw_parts(active, words));
            let mut tmp = [0u64; VEC_WORDS];
            init_active_mask(n_rows, act, &mut tmp);
            slice::from_raw_parts_mut(out, VEC_WORDS).copy_from_slice(&tmp);
        }
    } else {
        let mut prefix = *cl;
        prefix.npred = group_start as c_int;
        // SAFETY: evaluates prefix conjuncts.
        unsafe { sift_clause_eval(&prefix, vecs, n_raw, active, out) };
    }
    if group_start < idx_u {
        let mut or_pre = *cl;
        let cnt = idx_u - group_start;
        or_pre.npred = cnt as c_int;
        or_pre.pred[..cnt].copy_from_slice(&cl.pred[group_start..idx_u]);
        let mut or_true = [0u64; VEC_WORDS];
        // SAFETY: evaluates preceding OR arms against `out` and clears them.
        unsafe {
            sift_clause_eval(&or_pre, vecs, n_raw, out, or_true.as_mut_ptr());
            let dst = slice::from_raw_parts_mut(out, VEC_WORDS);
            for w in 0..words {
                dst[w] &= !or_true[w];
            }
        }
    }
}

/// Unions rows of `active` kept by any clause in `gates` (`sift_clause_union_rows`).
///
/// # Safety
/// `clauses`, `vecs`, `active`, and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_clause_union_rows(
    clauses: *const CSiftClause,
    vecs: *const *mut CSiftVec,
    n_raw: u32,
    active: *const u64,
    mut gates: u64,
    all_true: u64,
    out: *mut u64,
) {
    // SAFETY: `active` has `VEC_WORDS` readable `u64`s.
    let act = unsafe { slice::from_raw_parts(active, VEC_WORDS) };
    // SAFETY: `out` has `VEC_WORDS` writable `u64`s.
    let dst = unsafe { slice::from_raw_parts_mut(out, VEC_WORDS) };
    if (gates & all_true) != 0 {
        dst.copy_from_slice(act);
        return;
    }
    dst.fill(0);
    let mut bits = [0u64; VEC_WORDS];
    while gates != 0 {
        let ci = gates.trailing_zeros() as usize;
        gates &= gates - 1;
        bits.fill(0);
        // SAFETY: `clauses.add(ci)` is valid for every set bit in `gates`.
        unsafe {
            sift_clause_eval(
                clauses.add(ci),
                vecs,
                n_raw,
                core::ptr::null(),
                bits.as_mut_ptr(),
            )
        };
        for w in 0..VEC_WORDS {
            dst[w] |= bits[w] & act[w];
        }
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
