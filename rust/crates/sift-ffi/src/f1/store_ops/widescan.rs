//! Live C-ABI cutover for `src/col/f1/widescan.c`.

use crate::guard::host_try;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLT_INTERVAL;
use sift_abi::col::SIFT_COLT_MONEY;
use sift_abi::col::SIFT_COLT_NUMERIC;
use sift_col_api::format::SIFT_COL_MAX_LANES;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f1_col::wide_num::wide_zone_keeps;
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::f1::abi::ws::{
    SIFT_COL_ROUND_DOWN, SIFT_COL_ROUND_UP, SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT,
    SIFT_COLOP_IN, SIFT_COLOP_ISNULL, SIFT_COLOP_LE, SIFT_COLOP_LT, SIFT_COLOP_NE,
    SIFT_COLOP_NOTIN, SIFT_COLOP_NOTNULL, SIFT_COLOP_SHAPE, SIFT_COLW_ALL, SIFT_COLW_IN,
    SIFT_COLW_ISNULL, SIFT_COLW_NAN, SIFT_COLW_NONE, SIFT_COLW_NONNULL, SIFT_COLW_NONNULL_NONAN,
    SIFT_COLW_NOTIN, SIFT_COLW_NOTNULL, SIFT_COLW_PRED, SIFT_COLW_SHAPE, SIFT_COLW_SHAPE_FIRST,
    SiftColSelC, SiftColUnitC, SiftColVecC, SiftColWTestC, SiftColZoneC, r3_a_col_def,
    r3_a_col_filter_lane_try, r3_a_col_filter_try, r3_a_col_read_try, r3_a_col_sel_alloc_try,
    r3_a_col_sel_count, r3_a_col_zone_try, r3_a_colw_alts_try, r3_a_cseg_meta, r3_a_cseg_prune_try,
    r3_a_cseg_zone_try, r3_a_ctest_make_try, r3_a_datum_values_try, r3_a_def_is_image,
    r3_a_def_is_wide, r3_a_interval_lanes_try, r3_a_num_class_try, r3_a_numeric_image_try,
    r3_a_numeric_wide_key_try, r3_a_shape_apply_try, r3_a_shape_test_try,
};
use crate::f1::common::invariant_err;
use crate::f1::common::pg_alloc_aligned as pg_alloc;
use crate::f1::core::SiftCZoneC;
use crate::f1::core::ctest::{SiftCTestC, SiftColPredC};
use crate::ffi_guard;

const NC_FINITE: c_int = 0;
const NC_NAN: c_int = 1;

const SPECIAL_VERDICT: [[c_int; 6]; 3] = [
    [
        SIFT_COLW_NAN,
        SIFT_COLW_NONNULL_NONAN,
        SIFT_COLW_NONNULL_NONAN,
        SIFT_COLW_NONNULL,
        SIFT_COLW_NONE,
        SIFT_COLW_NAN,
    ],
    [
        SIFT_COLW_NONE,
        SIFT_COLW_NONNULL,
        SIFT_COLW_NONNULL_NONAN,
        SIFT_COLW_NONNULL_NONAN,
        SIFT_COLW_NAN,
        SIFT_COLW_NAN,
    ],
    [
        SIFT_COLW_NONE,
        SIFT_COLW_NONNULL,
        SIFT_COLW_NONE,
        SIFT_COLW_NONE,
        SIFT_COLW_NONNULL,
        SIFT_COLW_NONNULL,
    ],
];

#[inline]
unsafe fn is_wide_int(d: *const SiftColDef) -> bool {
    // SAFETY: `d` is a valid `SiftColDef` pointer.
    unsafe { r3_a_def_is_wide(d) && (*d).store == SIFT_COLS_INT }
}

#[inline]
fn is_numeric_wide(d: &SiftColDef) -> bool {
    d.col_type == SIFT_COLT_NUMERIC && d.store == SIFT_COLS_INT && d.lanes == 2
}

/// Direct infallible C-ABI export of `sift_colw_is_wide_pred`.
///
/// # Safety
/// `d` and `p` must be valid pointers.
pub unsafe extern "C" fn sift_colw_is_wide_pred(
    d: *const SiftColDef,
    p: *const SiftColPredC,
) -> bool {
    // SAFETY: `d` and `p` are valid pointers.
    unsafe { ((*p).op as u32) == SIFT_COLOP_SHAPE || is_wide_int(d) }
}

#[inline]
unsafe fn bits_or(dst: *mut u64, src: *const u64, nwords: usize) {
    for w in 0..nwords {
        // SAFETY: `dst` and `src` hold `nwords` words.
        unsafe { *dst.add(w) |= *src.add(w) };
    }
}

unsafe fn sel_copy_impl(
    unit: *const SiftColUnitC,
    base: &SiftColSelC,
) -> Result<*mut SiftColSelC, SiftError> {
    // SAFETY: allocates in `CurrentMemoryContext`.
    let s = unsafe { pg_alloc(ptr::null_mut(), size_of::<SiftColSelC>(), 8, false)? }
        as *mut SiftColSelC;
    crate::guard::host_try(|eb| {
        // SAFETY: `unit`, `s`, `eb` are valid.
        unsafe { r3_a_col_sel_alloc_try((*unit).src, base.n, s, eb) }
    })?;
    // SAFETY: `s.bits` and `base.bits` hold `base.nwords` words.
    unsafe {
        ptr::copy_nonoverlapping(base.bits, (*s).bits, base.nwords as usize);
        (*s).count = base.count;
    }
    Ok(s)
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colw_sel_copy(
    unit: *const SiftColUnitC,
    base: *const SiftColSelC,
    out: *mut *mut SiftColSelC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let s = unsafe { sel_copy_impl(unit, &*base)? };
        // SAFETY: `out` is valid.
        unsafe { *out = s };
        Ok(())
    })
}

unsafe fn lane_filter(
    unit: *const SiftColUnitC,
    leaf: c_int,
    op: c_int,
    key: i64,
    sel: *mut SiftColSelC,
) -> Result<(), SiftError> {
    // SAFETY: `sel` is valid.
    if unsafe { (*sel).count } == 0 {
        return Ok(());
    }
    let v = SiftColValueC {
        v: key as usize,
        len: 0,
        lo: 0,
        isnull: false,
        overflow: false,
        xp: ptr::null(),
        xplen: 0,
        tag: 0,
    };
    let p = SiftColPredC {
        col: leaf,
        op,
        nvals: 1,
        vals: &v,
        collid: 0,
        exc_pass: false,
    };
    let mut dummy = false;
    crate::guard::host_try(|eb| {
        // SAFETY: `unit`, `p`, `sel`, `eb` are valid.
        unsafe { r3_a_col_filter_lane_try(unit, &p, sel, &mut dummy, eb) }
    })?;
    Ok(())
}

unsafe fn pair_cmp(
    unit: *const SiftColUnitC,
    col: c_int,
    op: c_int,
    hi: i64,
    lo: i64,
    base: &SiftColSelC,
) -> Result<*mut SiftColSelC, SiftError> {
    // SAFETY: `unit` and `base` are valid.
    let b = unsafe { sel_copy_impl(unit, base)? };
    let strict = if (op as u32) == SIFT_COLOP_GE {
        SIFT_COLOP_GT as c_int
    } else if (op as u32) == SIFT_COLOP_LE {
        SIFT_COLOP_LT as c_int
    } else {
        op
    };
    // SAFETY: `unit` and `b` are valid.
    unsafe {
        lane_filter(unit, col, SIFT_COLOP_EQ as c_int, hi, b)?;
        lane_filter(unit, col + 1, op, lo, b)?;
    }
    if (op as u32) == SIFT_COLOP_EQ {
        return Ok(b);
    }
    // SAFETY: `unit` and `base` are valid.
    let a = unsafe { sel_copy_impl(unit, base)? };
    // SAFETY: `unit`, `a`, `b` are valid.
    unsafe {
        lane_filter(unit, col, strict, hi, a)?;
        bits_or((*a).bits, (*b).bits, (*a).nwords as usize);
        r3_a_col_sel_count(a);
    }
    Ok(a)
}

unsafe fn sel_assign(dst: *mut SiftColSelC, src: *const SiftColSelC) {
    // SAFETY: `dst` and `src` have the same `nwords`.
    unsafe {
        ptr::copy_nonoverlapping((*src).bits, (*dst).bits, (*dst).nwords as usize);
        r3_a_col_sel_count(dst);
    }
}

unsafe fn colw_ovf_rows_impl(
    unit: *const SiftColUnitC,
    col: c_int,
    sel: &SiftColSelC,
    out: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: `out` holds `sel.nwords` words.
    unsafe { ptr::write_bytes(out, 0, sel.nwords as usize) };
    // SAFETY: zero-init C struct.
    let mut z: SiftColZoneC = unsafe { core::mem::zeroed() };
    crate::guard::host_try(|eb| {
        // SAFETY: `unit`, `z`, `eb` are valid.
        unsafe { r3_a_col_zone_try(unit, col, &mut z, eb) }
    })?;
    if !z.has_ovf {
        return Ok(());
    }
    // SAFETY: zero-init C struct.
    let mut v: SiftColVecC = unsafe { core::mem::zeroed() };
    crate::guard::host_try(|eb| {
        // SAFETY: `unit`, `v`, `eb` are valid.
        unsafe { r3_a_col_read_try(unit, col, ptr::null(), &mut v, eb) }
    })?;
    if !v.ovf.is_null() {
        for w in 0..(sel.nwords as usize) {
            // SAFETY: `sel.bits`, `v.ovf`, `out` hold `sel.nwords` words.
            unsafe { *out.add(w) = *sel.bits.add(w) & *v.ovf.add(w) };
        }
    }
    Ok(())
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colw_ovf_rows(
    unit: *const SiftColUnitC,
    col: c_int,
    sel: *const SiftColSelC,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { colw_ovf_rows_impl(unit, col, &*sel, out) }
    })
}

unsafe fn colw_apply(
    unit: *const SiftColUnitC,
    t: &SiftColWTestC,
    sel: *mut SiftColSelC,
) -> Result<bool, SiftError> {
    let col = t.pred.col;
    // SAFETY: `unit` and `unit.src` are valid.
    let numw = unsafe { is_numeric_wide(&*r3_a_col_def((*unit).src, col)) };
    let mut nanp = t.nan_passes;
    // SAFETY: `sel` is valid.
    let nw = unsafe { (*sel).nwords as usize };
    let mut nan = vec![0u64; nw.max(1)];
    if numw {
        // SAFETY: `unit`, `sel`, `nan` are valid.
        unsafe { colw_ovf_rows_impl(unit, col, &*sel, nan.as_mut_ptr())? };
    }
    let nn = SiftColPredC {
        col,
        op: SIFT_COLOP_NOTNULL as c_int,
        nvals: 0,
        vals: ptr::null(),
        collid: 0,
        exc_pass: false,
    };
    let p: *const SiftColPredC = match t.verdict {
        SIFT_COLW_NONE => {
            // SAFETY: `sel.bits` holds `nw` words.
            unsafe {
                ptr::write_bytes((*sel).bits, 0, nw);
                (*sel).count = 0;
            }
            return Ok(false);
        }
        SIFT_COLW_ALL => {
            // SAFETY: `sel` is valid.
            return Ok(unsafe { (*sel).count > 0 });
        }
        SIFT_COLW_NAN => {
            // SAFETY: `sel.bits` holds `nw` words.
            unsafe {
                ptr::copy_nonoverlapping(nan.as_ptr(), (*sel).bits, nw);
                return Ok(r3_a_col_sel_count(sel) > 0);
            }
        }
        SIFT_COLW_NONNULL | SIFT_COLW_NONNULL_NONAN => {
            nanp = t.verdict == SIFT_COLW_NONNULL;
            &nn
        }
        SIFT_COLW_SHAPE => {
            let mut ok = false;
            crate::guard::host_try(|eb| {
                // SAFETY: `unit`, `t`, `sel`, `eb` are valid.
                unsafe { r3_a_shape_apply_try(unit, t, sel, &mut ok, eb) }
            })?;
            return Ok(ok);
        }
        _ => &t.pred,
    };
    let mut ok = false;
    crate::guard::host_try(|eb| {
        // SAFETY: `unit`, `p`, `sel`, `eb` are valid.
        unsafe { r3_a_col_filter_try(unit, p, 1, sel, &mut ok, eb) }
    })?;
    if !ok {
        // SAFETY: `sel.bits` holds `nw` words.
        unsafe { ptr::write_bytes((*sel).bits, 0, nw) };
    }
    for (w, &nan_w) in nan.iter().enumerate().take(nw) {
        // SAFETY: `sel.bits` holds `nw` words.
        unsafe {
            let cur = *(*sel).bits.add(w);
            *(*sel).bits.add(w) = if nanp { cur | nan_w } else { cur & !nan_w };
        }
    }
    // SAFETY: `sel` is valid.
    Ok(unsafe { r3_a_col_sel_count(sel) > 0 })
}

unsafe fn colw_filter_impl(
    unit: *const SiftColUnitC,
    p: &SiftColPredC,
    sel: *mut SiftColSelC,
) -> Result<bool, SiftError> {
    let col = p.col;
    let r: *mut SiftColSelC = match p.op as u32 {
        SIFT_COLOP_ISNULL | SIFT_COLOP_NOTNULL => {
            let mut ok = false;
            crate::guard::host_try(|eb| {
                // SAFETY: `unit`, `p`, `sel`, `eb` are valid.
                unsafe { r3_a_col_filter_lane_try(unit, p, sel, &mut ok, eb) }
            })?;
            return Ok(ok);
        }
        SIFT_COLOP_SHAPE => {
            // SAFETY: `p.vals[0].v` holds a `const SiftColWTest*`.
            let wt = unsafe { &*((*p.vals).v as *const SiftColWTestC) };
            // SAFETY: `unit`, `wt`, `sel` are valid.
            return unsafe { colw_apply(unit, wt, sel) };
        }
        SIFT_COLOP_EQ | SIFT_COLOP_GT | SIFT_COLOP_GE | SIFT_COLOP_LT | SIFT_COLOP_LE => {
            // SAFETY: `p.vals[0]` and `sel` are valid.
            unsafe { pair_cmp(unit, col, p.op, (*p.vals).v as i64, (*p.vals).lo, &*sel)? }
        }
        SIFT_COLOP_NE => {
            // SAFETY: `p.vals[0]` and `sel` are valid.
            unsafe {
                let v = &*p.vals;
                let lt = pair_cmp(unit, col, SIFT_COLOP_LT as c_int, v.v as i64, v.lo, &*sel)?;
                let gt = pair_cmp(unit, col, SIFT_COLOP_GT as c_int, v.v as i64, v.lo, &*sel)?;
                bits_or((*lt).bits, (*gt).bits, (*lt).nwords as usize);
                lt
            }
        }
        SIFT_COLOP_IN => {
            // SAFETY: `sel` and `p.vals[0..p.nvals]` are valid.
            unsafe {
                let acc = sel_copy_impl(unit, &*sel)?;
                ptr::write_bytes((*acc).bits, 0, (*acc).nwords as usize);
                for i in 0..(p.nvals as usize) {
                    let v = &*p.vals.add(i);
                    let one = pair_cmp(unit, col, SIFT_COLOP_EQ as c_int, v.v as i64, v.lo, &*sel)?;
                    bits_or((*acc).bits, (*one).bits, (*acc).nwords as usize);
                }
                acc
            }
        }
        SIFT_COLOP_NOTIN => {
            // SAFETY: `sel` and `p.vals[0..p.nvals]` are valid.
            unsafe {
                let cur = sel_copy_impl(unit, &*sel)?;
                for i in 0..(p.nvals as usize) {
                    if (*cur).count == 0 {
                        break;
                    }
                    let ne = SiftColPredC {
                        col,
                        op: SIFT_COLOP_NE as c_int,
                        nvals: 1,
                        vals: p.vals.add(i),
                        collid: 0,
                        exc_pass: false,
                    };
                    colw_filter_impl(unit, &ne, cur)?;
                }
                cur
            }
        }
        other => {
            return Err(invariant_err(format!(
                "sift_col: operator {other} on a wide integer leaf"
            )));
        }
    };
    // SAFETY: `sel` and `r` are valid.
    unsafe {
        sel_assign(sel, r);
        Ok((*sel).count > 0)
    }
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub unsafe fn sift_rs_colw_filter(
    unit: *const SiftColUnitC,
    p: *const SiftColPredC,
    sel: *mut SiftColSelC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let r = unsafe { colw_filter_impl(unit, &*p, sel)? };
        // SAFETY: `out` is valid.
        unsafe { *out = r };
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub unsafe fn sift_rs_colw_prune(
    seg: *mut c_void,
    p: *const SiftColPredC,
    keep: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { colw_prune_impl(seg, &*p, keep) }
    })
}

unsafe fn colw_prune_impl(
    seg: *mut c_void,
    p: &SiftColPredC,
    keep: *mut u64,
) -> Result<(), SiftError> {
    if (p.op as u32) == SIFT_COLOP_NE || (p.op as u32) == SIFT_COLOP_NOTIN {
        return Ok(());
    }
    let mut schema: *const SiftColSchema = ptr::null();
    let mut nsb: u32 = 0;
    // SAFETY: `seg` is a valid `SiftColSegment`.
    unsafe { r3_a_cseg_meta(seg, &mut schema, &mut nsb) };
    if (p.op as u32) == SIFT_COLOP_ISNULL || (p.op as u32) == SIFT_COLOP_NOTNULL {
        // SAFETY: zero-init `SiftCTestC`.
        let mut t: SiftCTestC = unsafe { core::mem::zeroed() };
        crate::guard::host_try(|eb| {
            // SAFETY: `schema.cols[p.col]`, `p`, `t`, `eb` are valid.
            unsafe {
                r3_a_ctest_make_try(
                    (*schema).cols.add(p.col as usize),
                    ptr::null_mut(),
                    p,
                    &mut t,
                    eb,
                )
            }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: `seg`, `t`, `keep`, `eb` are valid.
            unsafe { r3_a_cseg_prune_try(seg, p.col, &t, keep, 0, nsb, eb) }
        })?;
        return Ok(());
    }
    if (p.op as u32) == SIFT_COLOP_SHAPE {
        let mut alt = [ptr::null::<SiftColPredC>(); 2];
        let mut npred: [c_int; 2] = [0; 2];
        let mut nalt: c_int = 0;
        // SAFETY: `p.vals[0].v` holds `const SiftColWTest*`.
        let wt = unsafe { (*p.vals).v as *const SiftColWTestC };
        crate::guard::host_try(|eb| {
            // SAFETY: `wt`, `alt`, `npred`, `nalt`, `eb` are valid.
            unsafe { r3_a_colw_alts_try(wt, alt.as_mut_ptr(), npred.as_mut_ptr(), &mut nalt, eb) }
        })?;
        let nwords = crate::f1::abi::ws::col_nwords(nsb as usize);
        let mut any = vec![0u64; nwords.max(8)];
        let mut kept = vec![0u64; nwords.max(8)];
        for a in 0..(nalt as usize) {
            // SAFETY: `keep` holds `nwords` words.
            unsafe { ptr::copy_nonoverlapping(keep, kept.as_mut_ptr(), nwords) };
            for i in 0..(npred[a] as usize) {
                // SAFETY: `alt[a]` holds `npred[a]` predicates.
                let ap = unsafe { &*alt[a].add(i) };
                // SAFETY: zero-init `SiftCTestC`.
                let mut t: SiftCTestC = unsafe { core::mem::zeroed() };
                crate::guard::host_try(|eb| {
                    // SAFETY: `schema.cols[ap.col]`, `ap`, `t`, `eb` are valid.
                    unsafe {
                        r3_a_ctest_make_try(
                            (*schema).cols.add(ap.col as usize),
                            ptr::null_mut(),
                            ap,
                            &mut t,
                            eb,
                        )
                    }
                })?;
                // SAFETY: `seg`, `t`, `kept`, `eb` are valid.
                // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
                host_try(|eb| unsafe {
                    r3_a_cseg_prune_try(seg, ap.col, &t, kept.as_mut_ptr(), 0, nsb, eb)
                })?;
            }
            for w in 0..nwords {
                any[w] |= kept[w];
            }
        }
        if nalt > 0 {
            // SAFETY: `keep` holds `nwords` words.
            unsafe { ptr::copy_nonoverlapping(any.as_ptr(), keep, nwords) };
        }
        return Ok(());
    }
    let nvals = if (p.op as u32) == SIFT_COLOP_IN {
        p.nvals
    } else {
        1
    };
    let cmp_op = if (p.op as u32) == SIFT_COLOP_IN {
        SIFT_COLOP_EQ as c_int
    } else {
        p.op
    };
    for u in 0..nsb {
        // SAFETY: `keep` holds `nsb` bits.
        let is_set = unsafe { (((*keep.add((u >> 6) as usize)) >> (u & 63)) & 1) != 0 };
        if !is_set {
            continue;
        }
        // SAFETY: zero-init `SiftCZoneC`.
        let mut z0: SiftCZoneC = unsafe { core::mem::zeroed() };
        // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
        let mut z1: SiftCZoneC = unsafe { core::mem::zeroed() };
        crate::guard::host_try(|eb| {
            // SAFETY: `seg`, `z0`, `z1`, `eb` are valid.
            unsafe { r3_a_cseg_zone_try(seg, p.col, u, &mut z0, eb) }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: `seg`, `z1`, `eb` are valid.
            unsafe { r3_a_cseg_zone_try(seg, p.col + 1, u, &mut z1, eb) }
        })?;
        let mut any = false;
        for i in 0..(nvals as usize) {
            // SAFETY: `p.vals` holds `nvals` entries.
            let v = unsafe { &*p.vals.add(i) };
            if wide_zone_keeps(
                z0.min, z0.max, z0.nvals, z0.nnull, z0.flags, z1.min, z1.max, z1.flags, cmp_op,
                v.v as i64, v.lo,
            ) {
                any = true;
                break;
            }
        }
        if !any {
            // SAFETY: `keep` holds `nsb` bits.
            unsafe { *keep.add((u >> 6) as usize) &= !(1u64 << (u & 63)) };
        }
    }
    Ok(())
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_read_lanes(
    unit: *const SiftColUnitC,
    col: c_int,
    sel: *const SiftColSelC,
    vecs: *mut SiftColVecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `unit` and `unit.src` are valid.
        let d = unsafe { &*r3_a_col_def((*unit).src, col) };
        let nlanes = usize::from(d.lanes).max(1);
        for k in 0..nlanes {
            // SAFETY: `vecs` holds `nlanes` entries.
            host_try(|eb| unsafe {
                r3_a_col_read_try(unit, col + (k as c_int), sel, vecs.add(k), eb)
            })?;
        }
        Ok(())
    })
}

unsafe fn exact_key(def: &SiftColDef, d: usize, v: &mut SiftColValueC) -> Result<bool, SiftError> {
    // SAFETY: zero-init `SiftColValueC`.
    *v = unsafe { core::mem::zeroed() };
    // SAFETY: `def` is valid.
    if unsafe { r3_a_def_is_image(def) } {
        // SAFETY: zero-init `SiftColValueC` array.
        let mut lanes: [SiftColValueC; SIFT_COL_MAX_LANES as usize] =
            unsafe { core::mem::zeroed() };
        crate::guard::host_try(|eb| {
            // SAFETY: `def`, `lanes`, `eb` are valid.
            unsafe { r3_a_datum_values_try(def, d, lanes.as_mut_ptr(), eb) }
        })?;
        *v = lanes[0];
        return Ok(true);
    }
    if def.col_type == SIFT_COLT_MONEY {
        v.v = d;
        return Ok(true);
    }
    if def.col_type == SIFT_COLT_INTERVAL {
        let (mut l0, mut l1, mut l2) = (0i64, 0i64, 0i64);
        crate::guard::host_try(|eb| {
            // SAFETY: `d` is an Interval datum.
            unsafe { r3_a_interval_lanes_try(d, &mut l0, &mut l1, &mut l2, eb) }
        })?;
        v.v = l0 as usize;
        v.lo = l1;
        return Ok(true);
    }
    if def.store == SIFT_COLS_STR {
        let mut img = ptr::null();
        let mut len = 0u32;
        let mut dscale = 0i32;
        crate::guard::host_try(|eb| {
            // SAFETY: `d` is a Numeric datum.
            unsafe { r3_a_numeric_image_try(d, &mut len, &mut dscale, &mut img, eb) }
        })?;
        v.v = img as usize;
        v.len = len;
        return Ok(true);
    }
    let mut cls = 0;
    crate::guard::host_try(|eb| {
        // SAFETY: `d` is a Numeric datum.
        unsafe { r3_a_num_class_try(d, &mut cls, eb) }
    })?;
    if cls != NC_FINITE {
        return Ok(false);
    }
    let (mut d_hi, mut d_lo, mut d_st): (i64, i64, c_int) = (0, 0, 0);
    crate::guard::host_try(|eb| {
        // SAFETY: `d` is a Numeric datum.
        unsafe {
            r3_a_numeric_wide_key_try(
                c_int::from(def.scale),
                d,
                SIFT_COL_ROUND_DOWN,
                &mut d_hi,
                &mut d_lo,
                &mut d_st,
                eb,
            )
        }
    })?;
    if d_st != 0 {
        return Ok(false);
    }
    let (mut u_hi, mut u_lo, mut u_st): (i64, i64, c_int) = (0, 0, 0);
    crate::guard::host_try(|eb| {
        // SAFETY: `d` is a Numeric datum.
        unsafe {
            r3_a_numeric_wide_key_try(
                c_int::from(def.scale),
                d,
                SIFT_COL_ROUND_UP,
                &mut u_hi,
                &mut u_lo,
                &mut u_st,
                eb,
            )
        }
    })?;
    v.v = d_hi as usize;
    v.lo = d_lo;
    Ok(u_st == 0 && d_hi == u_hi && d_lo == u_lo)
}

fn set_test_pred(
    t: &mut SiftColWTestC,
    def: &SiftColDef,
    op: c_int,
    nvals: c_int,
    vals: *const SiftColValueC,
    nan_passes: bool,
) {
    t.verdict = SIFT_COLW_PRED;
    t.pred = SiftColPredC {
        col: c_int::from(def.id),
        op,
        nvals,
        vals,
        collid: 0,
        exc_pass: false,
    };
    t.nan_passes = nan_passes;
}

unsafe fn numeric_cmp_test(
    t: &mut SiftColWTestC,
    def: &SiftColDef,
    op: c_int,
    d: usize,
    mcxt: *mut HostMemCtx,
) -> Result<(), SiftError> {
    let mut cls = 0;
    crate::guard::host_try(|eb| {
        // SAFETY: `d` is a Numeric datum.
        unsafe { r3_a_num_class_try(d, &mut cls, eb) }
    })?;
    // SAFETY: `mcxt` is a valid PG MemoryContext.
    let v = unsafe { pg_alloc(mcxt, size_of::<SiftColValueC>(), 8, true)? } as *mut SiftColValueC;
    if cls != NC_FINITE {
        t.verdict = SPECIAL_VERDICT[(cls - NC_NAN) as usize][op as usize];
        return Ok(());
    }
    let (mut fl_hi, mut fl_lo, mut sf): (i64, i64, c_int) = (0, 0, 0);
    let (mut ce_hi, mut ce_lo, mut sc): (i64, i64, c_int) = (0, 0, 0);
    crate::guard::host_try(|eb| {
        // SAFETY: `d` is a Numeric datum.
        unsafe {
            r3_a_numeric_wide_key_try(
                c_int::from(def.scale),
                d,
                SIFT_COL_ROUND_DOWN,
                &mut fl_hi,
                &mut fl_lo,
                &mut sf,
                eb,
            )
        }
    })?;
    crate::guard::host_try(|eb| {
        // SAFETY: `d` is a Numeric datum.
        unsafe {
            r3_a_numeric_wide_key_try(
                c_int::from(def.scale),
                d,
                SIFT_COL_ROUND_UP,
                &mut ce_hi,
                &mut ce_lo,
                &mut sc,
                eb,
            )
        }
    })?;
    if op == 0 || op == 1 {
        // SAFETY: `v` was just allocated.
        unsafe {
            (*v).v = fl_hi as usize;
            (*v).lo = fl_lo;
        }
        if sf == 0 && sc == 0 && fl_hi == ce_hi && fl_lo == ce_lo {
            set_test_pred(t, def, (SIFT_COLOP_EQ as c_int) + op, 1, v, op == 1);
        } else {
            t.verdict = if op == 0 {
                SIFT_COLW_NONE
            } else {
                SIFT_COLW_NONNULL
            };
        }
        return Ok(());
    }
    let side = if op == 2 || op == 5 { sc } else { sf };
    if side != 0 {
        t.verdict = if op == 2 || op == 3 {
            if side > 0 {
                SIFT_COLW_NONNULL_NONAN
            } else {
                SIFT_COLW_NONE
            }
        } else if side < 0 {
            SIFT_COLW_NONNULL
        } else {
            SIFT_COLW_NAN
        };
    } else {
        // SAFETY: `v` was just allocated.
        unsafe {
            if op == 2 || op == 5 {
                (*v).v = ce_hi as usize;
                (*v).lo = ce_lo;
            } else {
                (*v).v = fl_hi as usize;
                (*v).lo = fl_lo;
            }
        }
        set_test_pred(t, def, (SIFT_COLOP_EQ as c_int) + op, 1, v, op >= 4);
    }
    Ok(())
}

unsafe fn list_test(
    t: &mut SiftColWTestC,
    def: &SiftColDef,
    notin: bool,
    nvals: c_int,
    vals: *const usize,
    isnull: *const bool,
    mcxt: *mut HostMemCtx,
) -> Result<(), SiftError> {
    let cap = (nvals.max(1)) as usize;
    // SAFETY: `mcxt` is valid.
    let keys =
        // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
        unsafe { pg_alloc(mcxt, cap * size_of::<SiftColValueC>(), 8, true)? } as *mut SiftColValueC;
    if nvals == 0 {
        t.verdict = if notin { SIFT_COLW_ALL } else { SIFT_COLW_NONE };
        return Ok(());
    }
    let mut n: c_int = 0;
    let mut nan = false;
    let numw = is_numeric_wide(def);
    for i in 0..(nvals as usize) {
        // SAFETY: `isnull` and `vals` hold `nvals` entries.
        if unsafe { *isnull.add(i) } {
            if notin {
                t.verdict = SIFT_COLW_NONE;
                return Ok(());
            }
            continue;
        }
        // SAFETY: `vals[i]` is valid.
        let val = unsafe { *vals.add(i) };
        if numw {
            let mut cls = 0;
            crate::guard::host_try(|eb| {
                // SAFETY: `val` is a Numeric datum.
                unsafe { r3_a_num_class_try(val, &mut cls, eb) }
            })?;
            nan |= cls == NC_NAN;
        }
        // SAFETY: `keys[n]` is within allocated `cap`.
        if unsafe { exact_key(def, val, &mut *keys.add(n as usize))? } {
            n += 1;
        }
    }
    if n == 0 {
        t.verdict = if notin {
            if nan {
                SIFT_COLW_NONNULL_NONAN
            } else {
                SIFT_COLW_NONNULL
            }
        } else if nan {
            SIFT_COLW_NAN
        } else {
            SIFT_COLW_NONE
        };
    } else {
        set_test_pred(
            t,
            def,
            (if notin {
                SIFT_COLOP_NOTIN
            } else {
                SIFT_COLOP_IN
            }) as c_int,
            n,
            keys,
            if notin { !nan } else { nan },
        );
    }
    Ok(())
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colw_test(
    def: *const SiftColDef,
    typid: u32,
    op: c_int,
    nvals: c_int,
    vals: *const usize,
    isnull: *const bool,
    mcxt: *mut HostMemCtx,
    t: *mut SiftColWTestC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe {
            let def_ref = &*def;
            ptr::write_bytes(t, 0, 1);
            let t_ref = &mut *t;
            t_ref.pred.col = c_int::from(def_ref.id);
            if op >= SIFT_COLW_SHAPE_FIRST && nvals > 0 && *isnull {
                t_ref.verdict = SIFT_COLW_NONE;
            } else if op >= SIFT_COLW_SHAPE_FIRST {
                let d = if nvals > 0 { *vals } else { 0 };
                host_try(|eb| r3_a_shape_test_try(def, typid, op, d, mcxt, t, eb))?;
            } else if op == SIFT_COLW_ISNULL || op == SIFT_COLW_NOTNULL {
                set_test_pred(
                    t_ref,
                    def_ref,
                    (if op == SIFT_COLW_ISNULL {
                        SIFT_COLOP_ISNULL
                    } else {
                        SIFT_COLOP_NOTNULL
                    }) as c_int,
                    0,
                    ptr::null(),
                    op == SIFT_COLW_NOTNULL,
                );
            } else if op == SIFT_COLW_IN || op == SIFT_COLW_NOTIN {
                list_test(
                    t_ref,
                    def_ref,
                    op == SIFT_COLW_NOTIN,
                    nvals,
                    vals,
                    isnull,
                    mcxt,
                )?;
            } else if *isnull {
                t_ref.verdict = SIFT_COLW_NONE;
            } else if is_numeric_wide(def_ref) {
                numeric_cmp_test(t_ref, def_ref, op, *vals, mcxt)?;
            } else {
                let v = pg_alloc(mcxt, size_of::<SiftColValueC>(), 8, true)? as *mut SiftColValueC;
                let _ = exact_key(def_ref, *vals, &mut *v)?;
                set_test_pred(t_ref, def_ref, (SIFT_COLOP_EQ as c_int) + op, 1, v, false);
            }
        }
        Ok(())
    })
}
