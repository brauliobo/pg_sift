//! Live C-ABI cutover for `src/col/f1/widescan.c`.

use crate::common::host_out;
use core::ffi::c_int;
use core::ptr;
use sift_abi::col::{
    SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_INTERVAL, SIFT_COLT_MONEY, SIFT_COLT_NUMERIC,
};
use sift_col_api::format::SIFT_COL_MAX_LANES;
use sift_pg_base::host_result;

use sift_abi::HostMemCtx;
use sift_f1_col::wide_num::wide_zone_keeps;
use sift_host::SiftError;

use crate::abi::ws::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL,
    SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL,
    SIFT_COL_CMP_SHAPE, SIFT_COL_ROUND_DOWN, SIFT_COL_ROUND_UP, SIFT_COLW_ALL, SIFT_COLW_IN,
    SIFT_COLW_ISNULL, SIFT_COLW_NAN, SIFT_COLW_NONE, SIFT_COLW_NONNULL, SIFT_COLW_NONNULL_NONAN,
    SIFT_COLW_NOTIN, SIFT_COLW_NOTNULL, SIFT_COLW_PRED, SIFT_COLW_SHAPE, SIFT_COLW_SHAPE_FIRST,
    SiftColSelC, SiftColUnitC, SiftColVecC, SiftColWTestC, SiftColZoneC, colw_alts_try, cseg_meta,
    cseg_prune_try, cseg_zone_try, ctest_make_try, datum_values_try, def_is_image, def_is_wide,
    interval_lanes_try, num_class_try, numeric_image_try, numeric_wide_key_try, shape_apply_try,
    shape_test_try, sift_col_sel_count, sift_rs_col_filter, sift_rs_col_filter_lane,
    sift_rs_col_read, sift_rs_col_sel_alloc, sift_rs_col_zone,
};
use crate::common::invariant_err;
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::core::SiftCZoneC;
use crate::core::ctest::{SiftCTestC, SiftColPredC};
use crate::table::col::api::SiftColDef;
use crate::table::col::dict::SiftColValueC;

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
    unsafe { def_is_wide(d) && (*d).store == SIFT_COLS_INT }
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
    unsafe { ((*p).op as u32) == SIFT_COL_CMP_SHAPE || is_wide_int(d) }
}

#[inline]
unsafe fn bits_or(dst: *mut u64, src: *const u64, nwords: usize) {
    for w in 0..nwords {
        // SAFETY: `dst` and `src` hold `nwords` words.
        unsafe { *dst.add(w) |= *src.add(w) };
    }
}

fn sel_copy_impl(unit: &SiftColUnitC, base: &SiftColSelC) -> Result<*mut SiftColSelC, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = pg_alloc(ptr::null_mut(), size_of::<SiftColSelC>(), 8, false)? as *mut SiftColSelC;
        host_result!(sift_rs_col_sel_alloc(unit.src.cast(), base.n, s))?;

        ptr::copy_nonoverlapping(base.bits, (*s).bits, base.nwords as usize);
        (*s).count = base.count;

        Ok(s)
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub unsafe fn sift_rs_colw_sel_copy(
    unit: *const SiftColUnitC,
    base: *const SiftColSelC,
    out: *mut *mut SiftColSelC,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid pointers.
    let s = unsafe { sel_copy_impl(&*(unit), &*base)? };
    // SAFETY: `out` is valid.
    unsafe { *out = s };
    Ok(())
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
    // SAFETY: `unit`, `p`, `sel` are valid.
    host_out(false, |output, err| unsafe {
        sift_rs_col_filter_lane(unit, &p, sel, output, err)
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let b = sel_copy_impl(&*(unit), base)?;
        let strict = if (op as u32) == SIFT_COL_CMP_GE {
            SIFT_COL_CMP_GT as c_int
        } else if (op as u32) == SIFT_COL_CMP_LE {
            SIFT_COL_CMP_LT as c_int
        } else {
            op
        };

        lane_filter(unit, col, SIFT_COL_CMP_EQ as c_int, hi, b)?;
        lane_filter(unit, col + 1, op, lo, b)?;

        if (op as u32) == SIFT_COL_CMP_EQ {
            return Ok(b);
        }
        let a = sel_copy_impl(&*(unit), base)?;

        lane_filter(unit, col, strict, hi, a)?;
        bits_or((*a).bits, (*b).bits, (*a).nwords as usize);
        sift_col_sel_count(a);

        Ok(a)
    }
}

unsafe fn sel_assign(dst: *mut SiftColSelC, src: &SiftColSelC) {
    // SAFETY: `dst` and `src` have the same `nwords`.
    unsafe {
        ptr::copy_nonoverlapping(src.bits, (*dst).bits, (*dst).nwords as usize);
        sift_col_sel_count(dst);
    }
}

unsafe fn colw_ovf_rows_impl(
    unit: *const SiftColUnitC,
    col: c_int,
    sel: &SiftColSelC,
    out: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        ptr::write_bytes(out, 0, sel.nwords as usize);
        let mut z: SiftColZoneC = core::mem::zeroed();
        host_result!(sift_rs_col_zone(unit, col, &mut z))?;
        if !z.has_ovf {
            return Ok(());
        }
        let mut v: SiftColVecC = core::mem::zeroed();
        host_result!(sift_rs_col_read(unit, col, ptr::null(), &mut v))?;
        if !v.ovf.is_null() {
            for w in 0..(sel.nwords as usize) {
                *out.add(w) = *sel.bits.add(w) & *v.ovf.add(w);
            }
        }
        Ok(())
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub unsafe fn sift_rs_colw_ovf_rows(
    unit: *const SiftColUnitC,
    col: c_int,
    sel: *const SiftColSelC,
    out: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid pointers.
    unsafe { colw_ovf_rows_impl(unit, col, &*sel, out) }
}

unsafe fn colw_apply(
    unit: *const SiftColUnitC,
    t: &SiftColWTestC,
    sel: *mut SiftColSelC,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let col = t.pred.col;
        let numw = is_numeric_wide(&*crate::scan::source::ops::sift_col_def(
            (*unit).src.cast(),
            col,
        ));
        let mut nanp = t.nan_passes;
        let nw = (*sel).nwords as usize;
        let mut nan = vec![0u64; nw.max(1)];
        if numw {
            colw_ovf_rows_impl(unit, col, &*sel, nan.as_mut_ptr())?;
        }
        let nn = SiftColPredC {
            col,
            op: SIFT_COL_CMP_NOTNULL as c_int,
            nvals: 0,
            vals: ptr::null(),
            collid: 0,
            exc_pass: false,
        };
        let p: *const SiftColPredC = match t.verdict {
            SIFT_COLW_NONE => {
                ptr::write_bytes((*sel).bits, 0, nw);
                (*sel).count = 0;

                return Ok(false);
            }
            SIFT_COLW_ALL => {
                return Ok((*sel).count > 0);
            }
            SIFT_COLW_NAN => {
                ptr::copy_nonoverlapping(nan.as_ptr(), (*sel).bits, nw);
                return Ok(sift_col_sel_count(sel) > 0);
            }
            SIFT_COLW_NONNULL | SIFT_COLW_NONNULL_NONAN => {
                nanp = t.verdict == SIFT_COLW_NONNULL;
                &nn
            }
            SIFT_COLW_SHAPE => {
                let ok = shape_apply_try(unit, t, sel)?;
                return Ok(ok);
            }
            _ => &t.pred,
        };
        let ok = host_out(false, |output, err| {
            sift_rs_col_filter(unit, p, 1, sel, output, err)
        })?;
        if !ok {
            ptr::write_bytes((*sel).bits, 0, nw);
        }
        for (w, &nan_w) in nan.iter().enumerate().take(nw) {
            let cur = *(*sel).bits.add(w);
            *(*sel).bits.add(w) = if nanp { cur | nan_w } else { cur & !nan_w };
        }
        Ok(sift_col_sel_count(sel) > 0)
    }
}

unsafe fn colw_filter_impl(
    unit: *const SiftColUnitC,
    p: &SiftColPredC,
    sel: *mut SiftColSelC,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let col = p.col;
        let r: *mut SiftColSelC = match p.op as u32 {
            SIFT_COL_CMP_ISNULL | SIFT_COL_CMP_NOTNULL => {
                let ok = host_out(false, |output, err| {
                    sift_rs_col_filter_lane(unit, p, sel, output, err)
                })?;
                return Ok(ok);
            }
            SIFT_COL_CMP_SHAPE => {
                let wt = &*((*p.vals).v as *const SiftColWTestC);
                return colw_apply(unit, wt, sel);
            }
            SIFT_COL_CMP_EQ | SIFT_COL_CMP_GT | SIFT_COL_CMP_GE | SIFT_COL_CMP_LT
            | SIFT_COL_CMP_LE => {
                pair_cmp(unit, col, p.op, (*p.vals).v as i64, (*p.vals).lo, &*sel)?
            }
            SIFT_COL_CMP_NE => {
                let v = &*p.vals;
                let lt = pair_cmp(unit, col, SIFT_COL_CMP_LT as c_int, v.v as i64, v.lo, &*sel)?;
                let gt = pair_cmp(unit, col, SIFT_COL_CMP_GT as c_int, v.v as i64, v.lo, &*sel)?;
                bits_or((*lt).bits, (*gt).bits, (*lt).nwords as usize);
                lt
            }
            SIFT_COL_CMP_IN => {
                let acc = sel_copy_impl(&*(unit), &*sel)?;
                ptr::write_bytes((*acc).bits, 0, (*acc).nwords as usize);
                for v in sift_pg_base::guard::opt_slice(p.vals, p.nvals as usize) {
                    let one =
                        pair_cmp(unit, col, SIFT_COL_CMP_EQ as c_int, v.v as i64, v.lo, &*sel)?;
                    bits_or((*acc).bits, (*one).bits, (*acc).nwords as usize);
                }
                acc
            }
            SIFT_COL_CMP_NOTIN => {
                let cur = sel_copy_impl(&*(unit), &*sel)?;
                for i in 0..(p.nvals as usize) {
                    if (*cur).count == 0 {
                        break;
                    }
                    let ne = SiftColPredC {
                        col,
                        op: SIFT_COL_CMP_NE as c_int,
                        nvals: 1,
                        vals: p.vals.add(i),
                        collid: 0,
                        exc_pass: false,
                    };
                    colw_filter_impl(unit, &ne, cur)?;
                }
                cur
            }
            other => {
                return Err(invariant_err(format!(
                    "sift_col: operator {other} on a wide integer leaf"
                )));
            }
        };

        sel_assign(sel, &*(r));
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
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller provides valid pointers.
    let r = unsafe { colw_filter_impl(unit, &*p, sel)? };
    *out = r;
    Ok(())
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub unsafe fn sift_rs_colw_prune(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    p: *const SiftColPredC,
    keep: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid pointers.
    unsafe { colw_prune_impl(seg, &*p, keep) }
}

unsafe fn colw_prune_impl(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    p: &SiftColPredC,
    keep: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if (p.op as u32) == SIFT_COL_CMP_NE || (p.op as u32) == SIFT_COL_CMP_NOTIN {
            return Ok(());
        }
        let mut schema = ptr::null();
        let mut nsb: u32 = 0;
        cseg_meta(seg, &mut schema, &mut nsb);
        let prune = |pred: &SiftColPredC, bits: *mut u64| {
            let mut test: SiftCTestC = core::mem::zeroed();
            let col = (*schema).cols.add(pred.col as usize);
            host_result!(ctest_make_try(col, ptr::null_mut(), pred, &mut test))?;
            host_result!(cseg_prune_try(seg, pred.col, &test, bits, 0, nsb))
        };
        if (p.op as u32) == SIFT_COL_CMP_ISNULL || (p.op as u32) == SIFT_COL_CMP_NOTNULL {
            return prune(p, keep);
        }
        if (p.op as u32) == SIFT_COL_CMP_SHAPE {
            let mut alt = [ptr::null::<SiftColPredC>(); 2];
            let mut npred: [c_int; 2] = [0; 2];

            let wt = { (*p.vals).v as *const SiftColWTestC };
            let nalt: c_int = host_out(0, |nalt, eb| {
                colw_alts_try(wt, alt.as_mut_ptr(), npred.as_mut_ptr(), nalt, eb)
            })?;
            let nwords = crate::abi::ws::col_nwords(nsb as usize);
            let mut any = vec![0u64; nwords.max(8)];
            let mut kept = vec![0u64; nwords.max(8)];
            for a in 0..(nalt as usize) {
                ptr::copy_nonoverlapping(keep, kept.as_mut_ptr(), nwords);
                for i in 0..(npred[a] as usize) {
                    let ap = &*alt[a].add(i);
                    prune(ap, kept.as_mut_ptr())?;
                }
                for w in 0..nwords {
                    any[w] |= kept[w];
                }
            }
            if nalt > 0 {
                ptr::copy_nonoverlapping(any.as_ptr(), keep, nwords);
            }
            return Ok(());
        }
        let nvals = if (p.op as u32) == SIFT_COL_CMP_IN {
            p.nvals
        } else {
            1
        };
        let cmp_op = if (p.op as u32) == SIFT_COL_CMP_IN {
            SIFT_COL_CMP_EQ as c_int
        } else {
            p.op
        };
        for u in 0..nsb {
            let is_set = (((*keep.add((u >> 6) as usize)) >> (u & 63)) & 1) != 0;
            if !is_set {
                continue;
            }
            let mut z0 = SiftCZoneC::default();
            let mut z1 = SiftCZoneC::default();
            host_result!(cseg_zone_try(seg, p.col, u, &mut z0))?;
            host_result!(cseg_zone_try(seg, p.col + 1, u, &mut z1))?;
            let mut any = false;
            for v in sift_pg_base::guard::opt_slice(p.vals, nvals as usize) {
                if wide_zone_keeps(
                    z0.min, z0.max, z0.nvals, z0.nnull, z0.flags, z1.min, z1.max, z1.flags, cmp_op,
                    v.v as i64, v.lo,
                ) {
                    any = true;
                    break;
                }
            }
            if !any {
                *keep.add((u >> 6) as usize) &= !(1u64 << (u & 63));
            }
        }
        Ok(())
    }
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub unsafe fn sift_rs_col_read_lanes(
    unit: *const SiftColUnitC,
    col: c_int,
    sel: *const SiftColSelC,
    vecs: *mut SiftColVecC,
) -> Result<(), SiftError> {
    // SAFETY: `unit` and `unit.src` are valid.
    let d = unsafe { &*crate::scan::source::ops::sift_col_def((*unit).src.cast(), col) };
    let nlanes = usize::from(d.lanes).max(1);
    for k in 0..nlanes {
        // SAFETY: `vecs` holds `nlanes` entries.
        unsafe { host_result!(sift_rs_col_read(unit, col + (k as c_int), sel, vecs.add(k))) }?;
    }
    Ok(())
}

fn exact_key(def: &SiftColDef, d: usize, v: &mut SiftColValueC) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *v = core::mem::zeroed();
        if def_is_image(def) {
            let mut lanes: [SiftColValueC; SIFT_COL_MAX_LANES as usize] = core::mem::zeroed();
            datum_values_try(def, d, lanes.as_mut_ptr())?;
            *v = lanes[0];
            return Ok(true);
        }
        if def.col_type == SIFT_COLT_MONEY {
            v.v = d;
            return Ok(true);
        }
        if def.col_type == SIFT_COLT_INTERVAL {
            let (mut l0, mut l1, mut l2) = (0i64, 0i64, 0i64);
            interval_lanes_try(d, &mut l0, &mut l1, &mut l2)?;
            v.v = l0 as usize;
            v.lo = l1;
            return Ok(true);
        }
        if def.store == SIFT_COLS_STR {
            let mut len = 0u32;
            let mut dscale = 0i32;
            let img = numeric_image_try(d, &mut len, &mut dscale)?;
            v.v = img as usize;
            v.len = len;
            return Ok(true);
        }
        let cls = num_class_try(d)?;
        if cls != NC_FINITE {
            return Ok(false);
        }
        let (d_st, d_hi, d_lo) =
            numeric_wide_key_try(c_int::from(def.scale), d, SIFT_COL_ROUND_DOWN)?;
        if d_st != 0 {
            return Ok(false);
        }
        let (u_st, u_hi, u_lo) =
            numeric_wide_key_try(c_int::from(def.scale), d, SIFT_COL_ROUND_UP)?;
        v.v = d_hi as usize;
        v.lo = d_lo;
        Ok(u_st == 0 && d_hi == u_hi && d_lo == u_lo)
    }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let cls = num_class_try(d)?;
        let v = pg_alloc(mcxt, size_of::<SiftColValueC>(), 8, true)? as *mut SiftColValueC;
        if cls != NC_FINITE {
            t.verdict = SPECIAL_VERDICT[(cls - NC_NAN) as usize][op as usize];
            return Ok(());
        }
        let (sf, fl_hi, fl_lo) =
            numeric_wide_key_try(c_int::from(def.scale), d, SIFT_COL_ROUND_DOWN)?;
        let (sc, ce_hi, ce_lo) =
            numeric_wide_key_try(c_int::from(def.scale), d, SIFT_COL_ROUND_UP)?;
        if op == 0 || op == 1 {
            (*v).v = fl_hi as usize;
            (*v).lo = fl_lo;

            if sf == 0 && sc == 0 && fl_hi == ce_hi && fl_lo == ce_lo {
                set_test_pred(t, def, (SIFT_COL_CMP_EQ as c_int) + op, 1, v, op == 1);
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
            if op == 2 || op == 5 {
                (*v).v = ce_hi as usize;
                (*v).lo = ce_lo;
            } else {
                (*v).v = fl_hi as usize;
                (*v).lo = fl_lo;
            }

            set_test_pred(t, def, (SIFT_COL_CMP_EQ as c_int) + op, 1, v, op >= 4);
        }
        Ok(())
    }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let cap = (nvals.max(1)) as usize;
        let keys = pg_alloc(mcxt, cap * size_of::<SiftColValueC>(), 8, true)? as *mut SiftColValueC;
        if nvals == 0 {
            t.verdict = if notin { SIFT_COLW_ALL } else { SIFT_COLW_NONE };
            return Ok(());
        }
        let mut n: c_int = 0;
        let mut nan = false;
        let numw = is_numeric_wide(def);
        for i in 0..(nvals as usize) {
            if *isnull.add(i) {
                if notin {
                    t.verdict = SIFT_COLW_NONE;
                    return Ok(());
                }
                continue;
            }
            let val = *vals.add(i);
            if numw {
                let cls = num_class_try(val)?;
                nan |= cls == NC_NAN;
            }
            if exact_key(def, val, &mut *keys.add(n as usize))? {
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
                    SIFT_COL_CMP_NOTIN
                } else {
                    SIFT_COL_CMP_IN
                }) as c_int,
                n,
                keys,
                if notin { !nan } else { nan },
            );
        }
        Ok(())
    }
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub unsafe fn sift_rs_colw_test(
    def: *const SiftColDef,
    typid: u32,
    op: c_int,
    nvals: c_int,
    vals: *const usize,
    isnull: *const bool,
    mcxt: *mut HostMemCtx,
    t: *mut SiftColWTestC,
) -> Result<(), SiftError> {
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
            host_result!(shape_test_try(def, typid, op, d, mcxt, t))?;
        } else if op == SIFT_COLW_ISNULL || op == SIFT_COLW_NOTNULL {
            set_test_pred(
                t_ref,
                def_ref,
                (if op == SIFT_COLW_ISNULL {
                    SIFT_COL_CMP_ISNULL
                } else {
                    SIFT_COL_CMP_NOTNULL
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
            set_test_pred(t_ref, def_ref, (SIFT_COL_CMP_EQ as c_int) + op, 1, v, false);
        }
    }
    Ok(())
}
