use core::cmp::Ordering;
use core::ffi::{c_char, c_int};
use core::{ptr, slice};

use crate::common::pg_f8_cmp;
use crate::source::predicate_sets::{
    CSiftArrQuery, SIFT_LIKE_NO, SIFT_LIKE_YES, iin_set_new_in, sift_f2_arr_match,
    sift_f2_iin_set_free, sift_f2_iin_set_new, sift_f2_iin_test, sift_f2_iprefix_test,
};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftColPred};

use super::*;
use sift_abi::SiftErrBuf;

use crate::map::month_day::pred_is_bound as col_pred_is_bound;

/// Returns whether a string predicate's collation prevents bytewise evaluation
/// (`sift_f2_collation_undecided`).
///
/// # Safety
/// `p` must be a valid `SiftColPred` pointer.
pub unsafe extern "C" fn sift_f2_collation_undecided(p: *const SiftColPred) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if p.is_null() {
            return false;
        }
        let pr = &*p;
        if pr.collid == 0 {
            return false;
        }

        !sift_f2e_pg_collation_deterministic(pr.collid, SiftErrBuf::uninit_header().as_mut_ptr())
            || (col_pred_is_bound(pr.op) && !sift_f2e_pg_collate_is_c(pr.collid))
    }
}

/// Returns the JSON tag (`SIFT_COLTAG_*`) of values stored directly in leaf `d` (`sift_f2_leaf_type`).
///
/// # Safety
/// `d` must be a valid `SiftColDef` pointer.
pub unsafe fn sift_f2_leaf_type(d: *const SiftColDef) -> u8 {
    if d.is_null() {
        return SIFT_COLTAG_NUMBER;
    }
    // SAFETY: `d` is non-null.
    let dr = unsafe { &*d };
    if dr.store == SIFT_COLS_STR {
        SIFT_COLTAG_STRING
    } else if dr.col_type == SIFT_COLT_BOOL {
        SIFT_COLTAG_BOOLEAN
    } else {
        SIFT_COLTAG_NUMBER
    }
}

#[inline]
fn json_type(d: &SiftColDef, isnull: bool, tag: u8) -> u8 {
    if !isnull {
        if tag != 0 {
            tag
        } else {
            // SAFETY: `d` is a valid reference.
            unsafe { sift_f2_leaf_type(d) }
        }
    } else if (SIFT_COLTAG_STRING..=SIFT_COLTAG_ARRAY).contains(&tag)
        || tag == SIFT_COLTAG_JNULL
        || tag == SIFT_COLTAG_UNSURE
    {
        tag
    } else {
        0
    }
}

unsafe fn str_verdict_in(
    ps: *mut CSiftPredSet,
    p: *const SiftColPred,
    s: *const c_char,
    len: u32,
) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pr = &*p;
        match pr.op {
            SIFT_COL_CMP_IPREFIX | SIFT_COL_CMP_IEQ => {
                let (v0, v1) = (&*pr.vals, &*pr.vals.add(1));

                sift_f2_iprefix_test(
                    s,
                    len,
                    v0.v.s.cast::<u8>(),
                    v0.len,
                    pr.op == SIFT_COL_CMP_IEQ,
                    v1.v.i != 0,
                )
            }
            SIFT_COL_CMP_IIN => {
                if !ps.is_null() {
                    let psr = &mut *ps;
                    if psr.iin.is_null() {
                        psr.iin = iin_set_new_in(psr.cx, p);
                    }
                    sift_f2_iin_test(psr.iin, s, len)
                } else {
                    let set = sift_f2_iin_set_new(p);
                    let v = sift_f2_iin_test(set, s, len);
                    sift_f2_iin_set_free(set);
                    v
                }
            }
            SIFT_COL_CMP_ARR_OVERLAP | SIFT_COL_CMP_ARR_CONTAINS => {
                let aq = (*pr.vals).v.s.cast_mut().cast::<CSiftArrQuery>();
                sift_f2_arr_match(aq, s.cast::<u8>(), len, pr.op == SIFT_COL_CMP_ARR_CONTAINS)
            }
            _ => {
                if sift_f2_str_pred_in(ps, p, s, len) {
                    SIFT_LIKE_YES
                } else {
                    SIFT_LIKE_NO
                }
            }
        }
    }
}

/// Evaluates any string/ext predicate on `(s, len)` without a cached `SiftPredSet` (`sift_f2_str_verdict`).
///
/// # Safety
/// `p` must be valid; `s` must be readable for `len` bytes.
pub unsafe extern "C" fn sift_f2_str_verdict(
    p: *const SiftColPred,
    s: *const c_char,
    len: u32,
) -> u32 {
    if p.is_null() {
        return SIFT_LIKE_NO;
    }
    // SAFETY: `p` and `s` are valid.
    unsafe { str_verdict_in(ptr::null_mut(), p, s, len) }
}

#[inline]
fn col_def_shape(d: &SiftColDef) -> i32 {
    i32::from(sift_pg_table::col::api::col_shape_of(
        d.lane, d.col_type, d.flags, d.lanes,
    ))
}

#[inline]
unsafe fn col_def_net_lane(d: *const SiftColDef) -> bool {
    // SAFETY: `d` is valid; when `lane > 0`, `d - lane` is the head `SiftColDef` in the schema array.
    let dr = unsafe { &*d };
    if dr.lane == 0 || (dr.flags & SIFT_COLD_SHAPE) == 0 {
        return false;
    }
    // SAFETY: head leaf sits `dr.lane` entries before `d`.
    let head = unsafe { &*d.sub(usize::from(dr.lane)) };
    col_def_shape(head) == SIFT_COL_SHAPE_INET
}

#[inline]
const fn col_def_array_image(d: &SiftColDef) -> bool {
    d.col_type == SIFT_COLT_VARLENA
        && d.lane == 0
        && (d.flags & (SIFT_COLD_SHAPE | SIFT_COLD_NOIMAGE | SIFT_COLD_LOSSY)) == 0
}

#[inline]
const fn f2_card_lane(d: &SiftColDef) -> bool {
    d.col_type == SIFT_COLT_VARLENA && d.lane == 1 && (d.flags & SIFT_COLD_SHAPE) == 0
}

fn ext_decided(d: &SiftColDef, p: &SiftColPred) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if p.op == SIFT_COL_CMP_ARR_OVERLAP || p.op == SIFT_COL_CMP_ARR_CONTAINS {
            if !col_def_array_image(d) {
                return false;
            }
            return p.collid == 0
                || sift_f2e_pg_collation_deterministic(
                    p.collid,
                    SiftErrBuf::uninit_header().as_mut_ptr(),
                );
        }
        if p.op == SIFT_COL_CMP_IIN {
            if d.store != SIFT_COLS_STR || d.lanes > 1 || d.lane != 0 {
                return false;
            }
            if p.collid != 0 {
                let ok = sift_f2e_pg_collation_deterministic(
                    p.collid,
                    SiftErrBuf::uninit_header().as_mut_ptr(),
                ) && sift_f2e_pg_collation_ascii_lower(
                    p.collid,
                    SiftErrBuf::uninit_header().as_mut_ptr(),
                );
                if !ok {
                    return false;
                }
            }
            if p.nvals > 0 && !p.vals.is_null() {
                let vals = slice::from_raw_parts(p.vals, p.nvals as usize);
                for vj in vals {
                    if !vj.isnull && vj.len > 0 {
                        if sift_like_has_high(vj.v.s.cast::<u8>(), vj.len as usize) {
                            return false;
                        }
                    }
                }
            }
            return true;
        }
        if d.store != SIFT_COLS_STR || d.lanes > 1 || d.lane != 0 || p.collid == 0 {
            return false;
        }

        sift_f2e_pg_collation_deterministic(p.collid, SiftErrBuf::uninit_header().as_mut_ptr())
            && sift_f2e_pg_collation_ascii_lower(p.collid, SiftErrBuf::uninit_header().as_mut_ptr())
            && !sift_like_has_high((*p.vals).v.s.cast::<u8>(), (*p.vals).len as usize)
    }
}

fn icontains_undecided(p: &SiftColPred) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if p.collid == 0
            || !sift_f2e_pg_collation_deterministic(
                p.collid,
                SiftErrBuf::uninit_header().as_mut_ptr(),
            )
        {
            return true;
        }
        if sift_f2e_pg_ctype_is_c(p.collid, SiftErrBuf::uninit_header().as_mut_ptr()) {
            return false;
        }

        !sift_f2e_pg_collation_ascii_lower(p.collid, SiftErrBuf::uninit_header().as_mut_ptr())
            || sift_like_has_high((*p.vals).v.s.cast::<u8>(), (*p.vals).len as usize)
    }
}

/// Returns whether stored leaf `d` cannot decide predicate `p` directly (`sift_f2_undecided`).
///
/// # Safety
/// `d` and `p` must be valid pointers (and if `d.lane > 0`, `d` must belong to a schema array).
pub unsafe extern "C" fn sift_f2_undecided(d: *const SiftColDef, p: *const SiftColPred) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if d.is_null() || p.is_null() {
            return true;
        }
        if col_def_net_lane(d) {
            return false;
        }
        let (dr, pr) = (&*d, &*p);
        if pr.op >= SIFT_COL_CMP_IPREFIX {
            return !ext_decided(dr, pr);
        }
        if dr.col_type == SIFT_COLT_OTHER {
            return pr.op != SIFT_COL_CMP_ISNULL && pr.op != SIFT_COL_CMP_NOTNULL;
        }
        if dr.lanes > 1
            || (dr.lane > 0 && !f2_card_lane(dr))
            || (dr.flags & SIFT_COLD_LOSSY) != 0
            || dr.col_type == SIFT_COLT_VARLENA
            || dr.col_type == SIFT_COLT_TIMETZ
            || pr.op == SIFT_COL_CMP_SHAPE
        {
            return true;
        }
        if pr.op == SIFT_COL_CMP_ICONTAINS {
            if icontains_undecided(pr) {
                return true;
            }
        }
        if dr.store == SIFT_COLS_STR {
            if sift_f2_collation_undecided(p) {
                return true;
            }
        }
        false
    }
}

#[inline]
const fn numeric_nan_verdict(op: u32) -> u32 {
    match op {
        SIFT_COL_CMP_GT | SIFT_COL_CMP_GE | SIFT_COL_CMP_NOTNULL => V_YES,
        SIFT_COL_CMP_EQ | SIFT_COL_CMP_LT | SIFT_COL_CMP_LE | SIFT_COL_CMP_IN
        | SIFT_COL_CMP_ISNULL => V_NO,
        _ => V_MAYBE,
    }
}

unsafe fn lane_row(p: *const SiftColPred, cv: &CColView, r: usize) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if *cv.isnull.add(r) {
            if !cv.tag.is_null() {
                if *cv.tag.add(r) != 0 {
                    return V_MAYBE;
                }
            }
            return V_NO;
        }
        let pr = &*p;
        if pr.op == SIFT_COL_CMP_NOTNULL {
            return V_YES;
        }
        let rv = *cv.i.add(r);
        if pr.op == SIFT_COL_CMP_IN {
            return if sift_f2_in_i64(ptr::null_mut(), p, rv) {
                V_YES
            } else {
                V_NO
            };
        }
        let c = (*pr.vals).v.i;
        let ord = match rv.cmp(&c) {
            Ordering::Less => -1,
            Ordering::Equal => 0,
            Ordering::Greater => 1,
        };
        if cmp_op(pr.op, ord) { V_YES } else { V_NO }
    }
}

unsafe fn shape_row(p: &SiftColPred, cv: *const CColView, r: usize) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let t = (*p.vals).v.s.cast::<CSiftColWTest>();
        let mut alt: [*const SiftColPred; 2] = [ptr::null(); 2];
        let mut npred: [c_int; 2] = [0; 2];
        let nalt =
            (crate::host().sift_colw_alts)(t.cast(), alt.as_mut_ptr().cast(), npred.as_mut_ptr());
        for a in 0..nalt.max(0) as usize {
            let np = npred[a].max(0) as usize;
            let mut k = 0usize;
            while k < np {
                let pk = alt[a].add(k);
                let lane_cv = &*cv.offset(((*pk).col - p.col) as isize);
                if lane_row(pk, lane_cv, r) == V_NO {
                    break;
                }
                k += 1;
            }
            if k == np {
                return V_MAYBE;
            }
        }
        if nalt > 0 || (*t).verdict == SIFT_COLW_NONE as u32 {
            V_NO
        } else {
            V_MAYBE
        }
    }
}

unsafe fn str_row(p: *const SiftColPred, ps: *mut CSiftPredSet, cv: &CColView, r: usize) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let wide = !cv.tag.is_null() && *cv.tag.add(r) == SIFT_COLTAG_WIDE_BLOB;
        let (s, len) = if !cv.dcode.is_null() {
            let code = (*cv.dcode.add(r)) as usize;
            let dict = &*cv.dict;
            let (start, end) = (*dict.off.add(code), *dict.off.add(code + 1));
            (dict.bytes.add(start as usize), end - start)
        } else if wide {
            let raw = *cv.s.add(r);
            let mut vlen = 0u32;
            let data = sift_f2e_pg_varlena_bytes(raw, &mut vlen);
            (data, vlen)
        } else {
            (*cv.s.add(r), *cv.slen.add(r))
        };
        let op = (*p).op;
        if op == SIFT_COL_CMP_IN || op == SIFT_COL_CMP_NOTIN {
            return if sift_f2_str_pred_in(ps, p, s, len) {
                V_YES
            } else {
                V_NO
            };
        }
        str_verdict_in(ps, p, s, len)
    }
}

/// Evaluates predicate `p` on row `r` of `cv` (`sift_f2_pred_row`).
///
/// # Safety
/// `d`, `p`, and `cv` must be valid pointers with row `r` in bounds; `ps` may be null or valid.
pub unsafe extern "C" fn sift_f2_pred_row(
    d: *const SiftColDef,
    p: *const SiftColPred,
    ps: *mut CSiftPredSet,
    cv: *const CColView,
    r: c_int,
) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if d.is_null() || p.is_null() || cv.is_null() || r < 0 {
            return V_MAYBE;
        }
        let idx = r as usize;
        let (dr, pr, cvr) = (&*d, &*p, &*cv);

        if pr.op == SIFT_COL_CMP_KEY_EXISTS {
            return if *cvr.keyp.add(idx) { V_YES } else { V_NO };
        }
        let isnull = *cvr.isnull.add(idx);
        let tag = if cvr.tag.is_null() {
            0
        } else {
            *cvr.tag.add(idx)
        };
        if pr.op == SIFT_COL_CMP_JSON_TYPE {
            let jtype = json_type(dr, isnull, tag);
            if jtype == SIFT_COLTAG_UNSURE {
                return V_MAYBE;
            }
            let mask = (*pr.vals).v.i;
            return if ((mask >> jtype) & 1) != 0 {
                V_YES
            } else {
                V_NO
            };
        }
        if isnull && tag == SIFT_COLTAG_UNSURE && dr.col_type == SIFT_COLT_NUMERIC {
            return numeric_nan_verdict(pr.op);
        }
        if isnull && tag != 0 {
            return if pr.exc_pass { V_YES } else { V_MAYBE };
        }
        if pr.op == SIFT_COL_CMP_ISNULL {
            return if isnull { V_YES } else { V_NO };
        }
        if pr.op == SIFT_COL_CMP_NOTNULL {
            return if isnull { V_NO } else { V_YES };
        }
        if isnull {
            return V_NO;
        }
        if pr.op == SIFT_COL_CMP_SHAPE {
            return shape_row(pr, cv, idx);
        }
        if sift_f2_undecided(d, p) {
            return V_MAYBE;
        }
        if cvr.kind == SIFT_CELL_STR {
            return str_row(p, ps, cvr, idx);
        }
        if pr.op == SIFT_COL_CMP_IN || pr.op == SIFT_COL_CMP_NOTIN {
            let hit = if cvr.kind == SIFT_CELL_INT {
                sift_f2_in_i64(ps, p, *cvr.i.add(idx))
            } else {
                sift_f2_in_f8(ps, p, *cvr.f.add(idx))
            };
            return if hit == (pr.op == SIFT_COL_CMP_IN) {
                V_YES
            } else {
                V_NO
            };
        }
        let ord = if cvr.kind == SIFT_CELL_INT {
            let (rv, cv0) = (*cvr.i.add(idx), (*pr.vals).v.i);
            match rv.cmp(&cv0) {
                Ordering::Less => -1,
                Ordering::Equal => 0,
                Ordering::Greater => 1,
            }
        } else {
            pg_f8_cmp(*cvr.f.add(idx), (*pr.vals).v.f)
        };
        if cmp_op(pr.op, ord) { V_YES } else { V_NO }
    }
}

/// Fast-path integer comparison filter clearing rejected bits in `sel` (`sift_f2_pred_int_refuse`).
///
/// # Safety
/// `d`, `p`, `cv`, and `sel` (covering `n` bits) must be valid pointers.
pub unsafe extern "C" fn sift_f2_pred_int_refuse(
    d: *const SiftColDef,
    p: *const SiftColPred,
    cv: *const CColView,
    n: c_int,
    sel: *mut u64,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if d.is_null() || p.is_null() || cv.is_null() || sel.is_null() {
            return false;
        }
        let (pr, cvr) = (&*p, &*cv);
        if cvr.kind != SIFT_CELL_INT
            || !cvr.tag.is_null()
            || pr.op < SIFT_COL_CMP_EQ
            || pr.op > SIFT_COL_CMP_GE
        {
            return false;
        }
        if sift_f2_undecided(d, p) {
            return false;
        }
        let c = (*pr.vals).v.i;
        let nwords = (n.max(0) as usize).div_ceil(64);
        for w in 0..nwords {
            let mut bits = *sel.add(w);
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let r = (w << 6) + bit;
                let isnull = *cvr.isnull.add(r);
                let ord = if isnull {
                    0
                } else {
                    let rv = *cvr.i.add(r);
                    match rv.cmp(&c) {
                        Ordering::Less => -1,
                        Ordering::Equal => 0,
                        Ordering::Greater => 1,
                    }
                };
                if isnull || !cmp_op(pr.op, ord) {
                    *sel.add(w) &= !(1u64 << bit);
                }
            }
        }
        true
    }
}

/// Clears bits in `sel` for rows where `sift_f2_pred_row` returns `V_NO` (`sift_f2_pred_refuse`).
///
/// # Safety
/// `d`, `p`, `cv`, and `sel` (covering `n` bits) must be valid pointers; `ps` may be null or valid.
pub unsafe extern "C" fn sift_f2_pred_refuse(
    d: *const SiftColDef,
    p: *const SiftColPred,
    ps: *mut CSiftPredSet,
    cv: *const CColView,
    n: c_int,
    sel: *mut u64,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if sift_f2_pred_int_refuse(d, p, cv, n, sel) {
            return;
        }
        if sel.is_null() {
            return;
        }
        let nwords = (n.max(0) as usize).div_ceil(64);
        for w in 0..nwords {
            let mut bits = *sel.add(w);
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let r = ((w << 6) + bit) as c_int;
                if sift_f2_pred_row(d, p, ps, cv, r) == V_NO {
                    *sel.add(w) &= !(1u64 << bit);
                }
            }
        }
    }
}

/// Appends derived network lane predicates after `preds[0..n]` (`sift_f2_net_lane_preds`).
///
/// # Safety
/// `defs` must cover every `preds[i].col`; `preds` must have capacity for appended lane preds.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_net_lane_preds(
    defs: *const SiftColDef,
    preds: *mut SiftColPred,
    n: c_int,
) -> c_int {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if defs.is_null() || preds.is_null() || n <= 0 {
            return n;
        }
        let mut out = n;
        for i in 0..n as usize {
            let pi = &*preds.add(i);
            if pi.op != SIFT_COL_CMP_SHAPE {
                continue;
            }
            let def = &*defs.add(pi.col as usize);
            if col_def_shape(def) != SIFT_COL_SHAPE_INET {
                continue;
            }
            let mut alt: [*const SiftColPred; 2] = [ptr::null(); 2];
            let mut npred: [c_int; 2] = [0; 2];
            let wt = (*pi.vals).v.s.cast::<CSiftColWTest>();
            if (crate::host().sift_colw_alts)(
                wt.cast(),
                alt.as_mut_ptr().cast(),
                npred.as_mut_ptr(),
            ) != 1
            {
                continue;
            }
            let add = npred[0].max(0) as usize;
            if add > 0 && !alt[0].is_null() {
                ptr::copy_nonoverlapping(alt[0], preds.add(out as usize), add);

                out += add as c_int;
            }
        }
        out
    }
}
