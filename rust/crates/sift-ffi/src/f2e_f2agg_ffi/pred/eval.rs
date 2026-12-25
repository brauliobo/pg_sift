use core::cmp::Ordering;
use core::ffi::{c_char, c_int};
use core::ptr;
use core::slice;

use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred};
use crate::f2e_f2agg_ffi::pg_f8_cmp;
use crate::f2e_f2agg_ffi::pred_ext::{
    CSiftArrQuery, SIFT_LIKE_NO, SIFT_LIKE_YES, iin_set_new_in, sift_f2_arr_match,
    sift_f2_iin_set_free, sift_f2_iin_set_new, sift_f2_iin_test, sift_f2_iprefix_test,
};

use super::*;
use sift_abi::SiftErrBuf;

#[inline]
const fn col_pred_is_bound(op: u32) -> bool {
    matches!(
        op,
        SIFT_COLOP_LT | SIFT_COLOP_LE | SIFT_COLOP_GT | SIFT_COLOP_GE
    )
}

/// Returns whether a string predicate's collation prevents bytewise evaluation
/// (`sift_f2_collation_undecided`).
///
/// # Safety
/// `p` must be a valid `SiftColPred` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_collation_undecided(p: *const SiftColPred) -> bool {
    if p.is_null() {
        return false;
    }
    // SAFETY: `p` is non-null.
    let pr = unsafe { &*p };
    if pr.collid == 0 {
        return false;
    }
    // SAFETY: PG_TRY-guarded collation hooks.
    unsafe {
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
unsafe fn json_type(d: &SiftColDef, isnull: bool, tag: u8) -> u8 {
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
    // SAFETY: `p` is non-null.
    let pr = unsafe { &*p };
    match pr.op {
        SIFT_COLOP_IPREFIX | SIFT_COLOP_IEQ => {
            // SAFETY: `pr.vals` holds at least 2 entries for `IPREFIX`/`IEQ`.
            let v0 = unsafe { &*pr.vals };
            // SAFETY: `pr.vals[1]` carries the `has_ik` flag.
            let v1 = unsafe { &*pr.vals.add(1) };
            // SAFETY: `s` and `v0.v.s` are valid string pointers.
            unsafe {
                sift_f2_iprefix_test(
                    s,
                    len,
                    v0.v.s.cast::<u8>(),
                    v0.len,
                    pr.op == SIFT_COLOP_IEQ,
                    v1.v.i != 0,
                )
            }
        }
        SIFT_COLOP_IIN => {
            if !ps.is_null() {
                // SAFETY: `ps` is non-null.
                let psr = unsafe { &mut *ps };
                if psr.iin.is_null() {
                    // SAFETY: allocates `SiftIinSet` directly in `psr.cx` without context switching.
                    psr.iin = unsafe { iin_set_new_in(psr.cx, p) };
                }
                // SAFETY: `psr.iin` and `s` are valid.
                unsafe { sift_f2_iin_test(psr.iin, s, len) }
            } else {
                // SAFETY: builds temporary `SiftIinSet`, tests, and frees it.
                let set = unsafe { sift_f2_iin_set_new(p) };
                // SAFETY: `set` and `s` are valid.
                let v = unsafe { sift_f2_iin_test(set, s, len) };
                // SAFETY: frees temporary `set`.
                unsafe { sift_f2_iin_set_free(set) };
                v
            }
        }
        SIFT_COLOP_ARR_OVERLAP | SIFT_COLOP_ARR_CONTAINS => {
            // SAFETY: `pr.vals[0].v.s` holds a `*mut CSiftArrQuery`.
            let aq = unsafe { (*pr.vals).v.s }.cast_mut().cast::<CSiftArrQuery>();
            // SAFETY: `aq` and `s` are valid.
            unsafe { sift_f2_arr_match(aq, s.cast::<u8>(), len, pr.op == SIFT_COLOP_ARR_CONTAINS) }
        }
        _ => {
            // SAFETY: `ps`, `p`, and `s` are valid.
            if unsafe { sift_f2_str_pred_in(ps, p, s, len) } {
                SIFT_LIKE_YES
            } else {
                SIFT_LIKE_NO
            }
        }
    }
}

/// Evaluates any string/ext predicate on `(s, len)` without a cached `SiftPredSet` (`sift_f2_str_verdict`).
///
/// # Safety
/// `p` must be valid; `s` must be readable for `len` bytes.
#[unsafe(no_mangle)]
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
    i32::from(crate::am_table_ffi::col_api::col_shape_of(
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

unsafe fn ext_decided(d: &SiftColDef, p: &SiftColPred) -> bool {
    if p.op == SIFT_COLOP_ARR_OVERLAP || p.op == SIFT_COLOP_ARR_CONTAINS {
        if !col_def_array_image(d) {
            return false;
        }
        // SAFETY: PG_TRY-guarded collation hook.
        return p.collid == 0
            || unsafe {
                sift_f2e_pg_collation_deterministic(
                    p.collid,
                    SiftErrBuf::uninit_header().as_mut_ptr(),
                )
            };
    }
    if p.op == SIFT_COLOP_IIN {
        if d.store != SIFT_COLS_STR || d.lanes > 1 || d.lane != 0 {
            return false;
        }
        if p.collid != 0 {
            // SAFETY: PG_TRY-guarded collation hooks.
            let ok = unsafe {
                sift_f2e_pg_collation_deterministic(
                    p.collid,
                    SiftErrBuf::uninit_header().as_mut_ptr(),
                ) && sift_f2e_pg_collation_ascii_lower(
                    p.collid,
                    SiftErrBuf::uninit_header().as_mut_ptr(),
                )
            };
            if !ok {
                return false;
            }
        }
        if p.nvals > 0 && !p.vals.is_null() {
            // SAFETY: `p.vals` holds `p.nvals` entries.
            let vals = unsafe { slice::from_raw_parts(p.vals, p.nvals as usize) };
            for vj in vals {
                if !vj.isnull && vj.len > 0 {
                    // SAFETY: `vj.v.s` is valid for `vj.len` bytes.
                    if unsafe { sift_like_has_high(vj.v.s.cast::<u8>(), vj.len as usize) } {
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
    // SAFETY: PG_TRY-guarded collation hooks and `p.vals[0]`.
    unsafe {
        sift_f2e_pg_collation_deterministic(p.collid, SiftErrBuf::uninit_header().as_mut_ptr())
            && sift_f2e_pg_collation_ascii_lower(p.collid, SiftErrBuf::uninit_header().as_mut_ptr())
            && !sift_like_has_high((*p.vals).v.s.cast::<u8>(), (*p.vals).len as usize)
    }
}

unsafe fn icontains_undecided(p: &SiftColPred) -> bool {
    // SAFETY: PG_TRY-guarded collation hooks.
    if p.collid == 0
        // SAFETY: caller guarantees valid C-ABI pointers and bounds.
        || !unsafe {
            sift_f2e_pg_collation_deterministic(p.collid, SiftErrBuf::uninit_header().as_mut_ptr())
        }
    {
        return true;
    }
    // SAFETY: PG_TRY-guarded collation hook.
    if unsafe { sift_f2e_pg_ctype_is_c(p.collid, SiftErrBuf::uninit_header().as_mut_ptr()) } {
        return false;
    }
    // SAFETY: PG_TRY-guarded collation hook and `p.vals[0]`.
    unsafe {
        !sift_f2e_pg_collation_ascii_lower(p.collid, SiftErrBuf::uninit_header().as_mut_ptr())
            || sift_like_has_high((*p.vals).v.s.cast::<u8>(), (*p.vals).len as usize)
    }
}

/// Returns whether stored leaf `d` cannot decide predicate `p` directly (`sift_f2_undecided`).
///
/// # Safety
/// `d` and `p` must be valid pointers (and if `d.lane > 0`, `d` must belong to a schema array).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_undecided(d: *const SiftColDef, p: *const SiftColPred) -> bool {
    if d.is_null() || p.is_null() {
        return true;
    }
    // SAFETY: `d` is valid in its schema array.
    if unsafe { col_def_net_lane(d) } {
        return false;
    }
    // SAFETY: `d` and `p` are valid.
    let dr = unsafe { &*d };
    // SAFETY: `p` is valid.
    let pr = unsafe { &*p };
    if pr.op >= SIFT_COLOP_IPREFIX {
        // SAFETY: `dr` and `pr` are valid.
        return !unsafe { ext_decided(dr, pr) };
    }
    if dr.col_type == SIFT_COLT_OTHER {
        return pr.op != SIFT_COLOP_ISNULL && pr.op != SIFT_COLOP_NOTNULL;
    }
    if dr.lanes > 1
        || (dr.lane > 0 && !f2_card_lane(dr))
        || (dr.flags & SIFT_COLD_LOSSY) != 0
        || dr.col_type == SIFT_COLT_VARLENA
        || dr.col_type == SIFT_COLT_TIMETZ
        || pr.op == SIFT_COLOP_SHAPE
    {
        return true;
    }
    if pr.op == SIFT_COLOP_ICONTAINS {
        // SAFETY: `pr` is valid.
        if unsafe { icontains_undecided(pr) } {
            return true;
        }
    }
    if dr.store == SIFT_COLS_STR {
        // SAFETY: `p` is valid.
        if unsafe { sift_f2_collation_undecided(p) } {
            return true;
        }
    }
    false
}

#[inline]
const fn numeric_nan_verdict(op: u32) -> u32 {
    match op {
        SIFT_COLOP_GT | SIFT_COLOP_GE | SIFT_COLOP_NOTNULL => V_YES,
        SIFT_COLOP_EQ | SIFT_COLOP_LT | SIFT_COLOP_LE | SIFT_COLOP_IN | SIFT_COLOP_ISNULL => V_NO,
        _ => V_MAYBE,
    }
}

unsafe fn lane_row(p: *const SiftColPred, cv: &CColView, r: usize) -> u32 {
    // SAFETY: `r` is within the batch of `cv`.
    if unsafe { *cv.isnull.add(r) } {
        if !cv.tag.is_null() {
            // SAFETY: `r` is within `cv.tag`.
            if unsafe { *cv.tag.add(r) } != 0 {
                return V_MAYBE;
            }
        }
        return V_NO;
    }
    // SAFETY: `p` is valid.
    let pr = unsafe { &*p };
    if pr.op == SIFT_COLOP_NOTNULL {
        return V_YES;
    }
    // SAFETY: `cv.i` holds row `r`.
    let rv = unsafe { *cv.i.add(r) };
    if pr.op == SIFT_COLOP_IN {
        // SAFETY: `p` is valid.
        return if unsafe { sift_f2_in_i64(ptr::null_mut(), p, rv) } {
            V_YES
        } else {
            V_NO
        };
    }
    // SAFETY: `pr.vals[0]` holds integer constant.
    let c = unsafe { (*pr.vals).v.i };
    let ord = match rv.cmp(&c) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    };
    if cmp_op(pr.op, ord) { V_YES } else { V_NO }
}

unsafe fn shape_row(p: &SiftColPred, cv: *const CColView, r: usize) -> u32 {
    // SAFETY: `p.vals[0].v.s` points to `CSiftColWTest`.
    let t = unsafe { (*p.vals).v.s }.cast::<CSiftColWTest>();
    let mut alt: [*const SiftColPred; 2] = [ptr::null(); 2];
    let mut npred: [c_int; 2] = [0; 2];
    // SAFETY: `sift_colw_alts` fills `alt` and `npred`.
    let nalt = unsafe { sift_colw_alts(t.cast(), alt.as_mut_ptr().cast(), npred.as_mut_ptr()) };
    for a in 0..nalt.max(0) as usize {
        let np = npred[a].max(0) as usize;
        let mut k = 0usize;
        while k < np {
            // SAFETY: `alt[a]` holds `np` predicates.
            let pk = unsafe { alt[a].add(k) };
            // SAFETY: lane offset `(*pk).col - p.col` is within `cv`.
            let lane_cv = unsafe { &*cv.offset(((*pk).col - p.col) as isize) };
            // SAFETY: `pk` and `lane_cv` are valid.
            if unsafe { lane_row(pk, lane_cv, r) } == V_NO {
                break;
            }
            k += 1;
        }
        if k == np {
            return V_MAYBE;
        }
    }
    // SAFETY: `t` is valid.
    if nalt > 0 || unsafe { (*t).verdict == SIFT_COLW_NONE } {
        V_NO
    } else {
        V_MAYBE
    }
}

unsafe fn str_row(p: *const SiftColPred, ps: *mut CSiftPredSet, cv: &CColView, r: usize) -> u32 {
    // SAFETY: `cv.tag` (if non-null) has entry `r`.
    let wide = !cv.tag.is_null() && unsafe { *cv.tag.add(r) == SIFT_COLTAG_WIDE_BLOB };
    let (s, len) = if !cv.dcode.is_null() {
        // SAFETY: `cv.dcode` and `cv.dict` are valid.
        let code = unsafe { *cv.dcode.add(r) } as usize;
        // SAFETY: `cv.dict` is non-null when `cv.dcode` is non-null.
        let dict = unsafe { &*cv.dict };
        // SAFETY: `code + 1 <= dict.n` within `dict.off`.
        let start = unsafe { *dict.off.add(code) };
        // SAFETY: `code + 1 <= dict.n` within `dict.off`.
        let end = unsafe { *dict.off.add(code + 1) };
        // SAFETY: `dict.bytes` covers `start..end`.
        (unsafe { dict.bytes.add(start as usize) }, end - start)
    } else if wide {
        // SAFETY: `cv.s[r]` holds a detoasted varlena datum.
        let raw = unsafe { *cv.s.add(r) };
        let mut vlen = 0u32;
        // SAFETY: pure pointer-arithmetic C helper for PG `VARDATA_ANY`/`VARSIZE_ANY_EXHDR`.
        let data = unsafe { sift_f2e_pg_varlena_bytes(raw, &mut vlen) };
        (data, vlen)
    } else {
        // SAFETY: `cv.s` and `cv.slen` hold row `r`.
        (unsafe { *cv.s.add(r) }, unsafe { *cv.slen.add(r) })
    };
    // SAFETY: `p` is valid.
    let op = unsafe { (*p).op };
    if op == SIFT_COLOP_IN || op == SIFT_COLOP_NOTIN {
        // SAFETY: `ps`, `p`, and `s` are valid.
        return if unsafe { sift_f2_str_pred_in(ps, p, s, len) } {
            V_YES
        } else {
            V_NO
        };
    }
    // SAFETY: `ps`, `p`, and `s` are valid.
    unsafe { str_verdict_in(ps, p, s, len) }
}

/// Evaluates predicate `p` on row `r` of `cv` (`sift_f2_pred_row`).
///
/// # Safety
/// `d`, `p`, and `cv` must be valid pointers with row `r` in bounds; `ps` may be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pred_row(
    d: *const SiftColDef,
    p: *const SiftColPred,
    ps: *mut CSiftPredSet,
    cv: *const CColView,
    r: c_int,
) -> u32 {
    if d.is_null() || p.is_null() || cv.is_null() || r < 0 {
        return V_MAYBE;
    }
    let idx = r as usize;
    // SAFETY: `d`, `p`, and `cv` are non-null and valid.
    let dr = unsafe { &*d };
    // SAFETY: `p` is valid.
    let pr = unsafe { &*p };
    // SAFETY: `cv` is valid.
    let cvr = unsafe { &*cv };

    if pr.op == SIFT_COLOP_KEY_EXISTS {
        // SAFETY: `cvr.keyp` holds row `idx`.
        return if unsafe { *cvr.keyp.add(idx) } {
            V_YES
        } else {
            V_NO
        };
    }
    // SAFETY: `cvr.isnull` holds row `idx`.
    let isnull = unsafe { *cvr.isnull.add(idx) };
    let tag = if cvr.tag.is_null() {
        0
    } else {
        // SAFETY: `cvr.tag` holds row `idx`.
        unsafe { *cvr.tag.add(idx) }
    };
    if pr.op == SIFT_COLOP_JSON_TYPE {
        // SAFETY: `dr` is valid.
        let jtype = unsafe { json_type(dr, isnull, tag) };
        if jtype == SIFT_COLTAG_UNSURE {
            return V_MAYBE;
        }
        // SAFETY: `pr.vals[0].v.i` holds the JSON type bitmask.
        let mask = unsafe { (*pr.vals).v.i };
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
    if pr.op == SIFT_COLOP_ISNULL {
        return if isnull { V_YES } else { V_NO };
    }
    if pr.op == SIFT_COLOP_NOTNULL {
        return if isnull { V_NO } else { V_YES };
    }
    if isnull {
        return V_NO;
    }
    if pr.op == SIFT_COLOP_SHAPE {
        // SAFETY: `pr` and `cv` (including trailing lanes) are valid.
        return unsafe { shape_row(pr, cv, idx) };
    }
    // SAFETY: `d` and `p` are valid.
    if unsafe { sift_f2_undecided(d, p) } {
        return V_MAYBE;
    }
    if cvr.kind == SIFT_CELL_STR {
        // SAFETY: `p`, `ps`, `cvr` are valid.
        return unsafe { str_row(p, ps, cvr, idx) };
    }
    if pr.op == SIFT_COLOP_IN || pr.op == SIFT_COLOP_NOTIN {
        let hit = if cvr.kind == SIFT_CELL_INT {
            // SAFETY: `cvr.i` holds row `idx`.
            unsafe { sift_f2_in_i64(ps, p, *cvr.i.add(idx)) }
        } else {
            // SAFETY: `cvr.f` holds row `idx`.
            unsafe { sift_f2_in_f8(ps, p, *cvr.f.add(idx)) }
        };
        return if hit == (pr.op == SIFT_COLOP_IN) {
            V_YES
        } else {
            V_NO
        };
    }
    let ord = if cvr.kind == SIFT_CELL_INT {
        // SAFETY: `cvr.i[idx]` is valid.
        let rv = unsafe { *cvr.i.add(idx) };
        // SAFETY: `pr.vals[0].v.i` is valid.
        let cv0 = unsafe { (*pr.vals).v.i };
        match rv.cmp(&cv0) {
            Ordering::Less => -1,
            Ordering::Equal => 0,
            Ordering::Greater => 1,
        }
    } else {
        // SAFETY: `cvr.f[idx]` and `pr.vals[0].v.f` are valid.
        pg_f8_cmp(unsafe { *cvr.f.add(idx) }, unsafe { (*pr.vals).v.f })
    };
    if cmp_op(pr.op, ord) { V_YES } else { V_NO }
}

/// Fast-path integer comparison filter clearing rejected bits in `sel` (`sift_f2_pred_int_refuse`).
///
/// # Safety
/// `d`, `p`, `cv`, and `sel` (covering `n` bits) must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pred_int_refuse(
    d: *const SiftColDef,
    p: *const SiftColPred,
    cv: *const CColView,
    n: c_int,
    sel: *mut u64,
) -> bool {
    if d.is_null() || p.is_null() || cv.is_null() || sel.is_null() {
        return false;
    }
    // SAFETY: `p` and `cv` are valid.
    let pr = unsafe { &*p };
    // SAFETY: `cv` is valid.
    let cvr = unsafe { &*cv };
    if cvr.kind != SIFT_CELL_INT
        || !cvr.tag.is_null()
        || pr.op < SIFT_COLOP_EQ
        || pr.op > SIFT_COLOP_GE
    {
        return false;
    }
    // SAFETY: `d` and `p` are valid.
    if unsafe { sift_f2_undecided(d, p) } {
        return false;
    }
    // SAFETY: `pr.vals[0]` holds integer constant.
    let c = unsafe { (*pr.vals).v.i };
    let nwords = (n.max(0) as usize).div_ceil(64);
    for w in 0..nwords {
        // SAFETY: `w < nwords` within `sel`.
        let mut bits = unsafe { *sel.add(w) };
        while bits != 0 {
            let bit = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let r = (w << 6) + bit;
            // SAFETY: `r < n` within `cvr.isnull` and `cvr.i`.
            let isnull = unsafe { *cvr.isnull.add(r) };
            let ord = if isnull {
                0
            } else {
                // SAFETY: `r < n` within `cvr.i`.
                let rv = unsafe { *cvr.i.add(r) };
                match rv.cmp(&c) {
                    Ordering::Less => -1,
                    Ordering::Equal => 0,
                    Ordering::Greater => 1,
                }
            };
            if isnull || !cmp_op(pr.op, ord) {
                // SAFETY: `w < nwords` within `sel`.
                unsafe { *sel.add(w) &= !(1u64 << bit) };
            }
        }
    }
    true
}

/// Clears bits in `sel` for rows where `sift_f2_pred_row` returns `V_NO` (`sift_f2_pred_refuse`).
///
/// # Safety
/// `d`, `p`, `cv`, and `sel` (covering `n` bits) must be valid pointers; `ps` may be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pred_refuse(
    d: *const SiftColDef,
    p: *const SiftColPred,
    ps: *mut CSiftPredSet,
    cv: *const CColView,
    n: c_int,
    sel: *mut u64,
) {
    // SAFETY: delegates fast path to `sift_f2_pred_int_refuse`.
    if unsafe { sift_f2_pred_int_refuse(d, p, cv, n, sel) } {
        return;
    }
    if sel.is_null() {
        return;
    }
    let nwords = (n.max(0) as usize).div_ceil(64);
    for w in 0..nwords {
        // SAFETY: `w < nwords` within `sel`.
        let mut bits = unsafe { *sel.add(w) };
        while bits != 0 {
            let bit = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let r = ((w << 6) + bit) as c_int;
            // SAFETY: `d`, `p`, `ps`, `cv` are valid for row `r`.
            if unsafe { sift_f2_pred_row(d, p, ps, cv, r) } == V_NO {
                // SAFETY: `w < nwords` within `sel`.
                unsafe { *sel.add(w) &= !(1u64 << bit) };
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
    if defs.is_null() || preds.is_null() || n <= 0 {
        return n;
    }
    let mut out = n;
    for i in 0..n as usize {
        // SAFETY: `i < n` within `preds`.
        let pi = unsafe { &*preds.add(i) };
        if pi.op != SIFT_COLOP_SHAPE {
            continue;
        }
        // SAFETY: `pi.col` indexes `defs`.
        let def = unsafe { &*defs.add(pi.col as usize) };
        if col_def_shape(def) != SIFT_COL_SHAPE_INET {
            continue;
        }
        let mut alt: [*const SiftColPred; 2] = [ptr::null(); 2];
        let mut npred: [c_int; 2] = [0; 2];
        // SAFETY: `pi.vals[0].v.s` points to `CSiftColWTest`.
        let wt = unsafe { (*pi.vals).v.s }.cast::<CSiftColWTest>();
        // SAFETY: `sift_colw_alts` fills `alt` and `npred`.
        if unsafe { sift_colw_alts(wt.cast(), alt.as_mut_ptr().cast(), npred.as_mut_ptr()) } != 1 {
            continue;
        }
        let add = npred[0].max(0) as usize;
        if add > 0 && !alt[0].is_null() {
            // SAFETY: caller reserves `SIFT_COL_SHAPE_PREDS` slots per shape predicate after `n`.
            unsafe {
                ptr::copy_nonoverlapping(alt[0], preds.add(out as usize), add);
            }
            out += add as c_int;
        }
    }
    out
}
