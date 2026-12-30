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
use crate::common::host_out;
use crate::common::{invariant_err, pg_alloc_aligned as pg_alloc};
use crate::core::SiftCZoneC;
use crate::core::ctest::{SiftCTestC, SiftColPredC};
use crate::table::col::api::SiftColDef;
use crate::table::col::dict::SiftColValueC;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::col::{
    SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_INTERVAL, SIFT_COLT_MONEY, SIFT_COLT_NUMERIC,
};
use sift_col_api::format::SIFT_COL_MAX_LANES;
use sift_f1_col::wide_num::{WideZone, wide_zone_keeps};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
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
fn is_wide_int(d: &SiftColDef) -> bool {
    def_is_wide(d) && d.store == SIFT_COLS_INT
}
#[inline]
fn is_numeric_wide(d: &SiftColDef) -> bool {
    d.col_type == SIFT_COLT_NUMERIC && d.store == SIFT_COLS_INT && d.lanes == 2
}
pub unsafe fn sift_colw_is_wide_pred(d: *const SiftColDef, p: &SiftColPredC) -> bool {
    unsafe { (p.op as u32) == SIFT_COL_CMP_SHAPE || is_wide_int(&*d) }
}
#[inline]
unsafe fn bits_or(dst: *mut u64, src: *const u64, nwords: usize) {
    unsafe {
        for (d, &s) in opt_slice_mut(dst, nwords)
            .iter_mut()
            .zip(opt_slice(src, nwords))
        {
            *d |= s;
        }
    }
}
fn sel_copy_impl(unit: &SiftColUnitC, base: &SiftColSelC) -> Result<*mut SiftColSelC, SiftError> {
    unsafe {
        let s_ptr =
            pg_alloc(ptr::null_mut(), size_of::<SiftColSelC>(), 8, false)? as *mut SiftColSelC;
        host_result!(sift_rs_col_sel_alloc(unit.src.cast(), base.n, s_ptr))?;
        let s = &mut *s_ptr;
        sift_pg_base::guard::copy_opt(base.bits, s.bits, base.nwords as usize);
        s.count = base.count;
        Ok(s_ptr)
    }
}
pub unsafe fn sift_rs_colw_sel_copy(
    unit: &SiftColUnitC,
    base: &SiftColSelC,
    out: *mut *mut SiftColSelC,
) -> Result<(), SiftError> {
    let s = sel_copy_impl(unit, base)?;
    unsafe { *out = s };
    Ok(())
}
unsafe fn lane_filter(
    unit: &SiftColUnitC,
    leaf: c_int,
    op: c_int,
    key: i64,
    sel: &mut SiftColSelC,
) -> Result<(), SiftError> {
    unsafe {
        if sel.count == 0 {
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
        host_out(false, |output, err| {
            sift_rs_col_filter_lane(unit, &p, sel, output, err)
        })?;
        Ok(())
    }
}
unsafe fn pair_cmp(
    unit: &SiftColUnitC,
    col: c_int,
    op: c_int,
    hi: i64,
    lo: i64,
    base: &SiftColSelC,
) -> Result<*mut SiftColSelC, SiftError> {
    unsafe {
        let b_ptr = sel_copy_impl(unit, base)?;
        let b = &mut *b_ptr;
        let strict = if (op as u32) == SIFT_COL_CMP_GE {
            SIFT_COL_CMP_GT as i32
        } else if (op as u32) == SIFT_COL_CMP_LE {
            SIFT_COL_CMP_LT as i32
        } else {
            op
        };
        lane_filter(unit, col, SIFT_COL_CMP_EQ as i32, hi, b)?;
        lane_filter(unit, col + 1, op, lo, b)?;
        if (op as u32) == SIFT_COL_CMP_EQ {
            return Ok(b_ptr);
        }
        let a_ptr = sel_copy_impl(unit, base)?;
        let a = &mut *a_ptr;
        lane_filter(unit, col, strict, hi, a)?;
        bits_or(a.bits, b.bits, a.nwords as usize);
        sift_col_sel_count(a);
        Ok(a_ptr)
    }
}
unsafe fn sel_assign(dst: &mut SiftColSelC, src: &SiftColSelC) {
    unsafe {
        sift_pg_base::guard::copy_opt(src.bits, dst.bits, dst.nwords as usize);
        sift_col_sel_count(dst);
    }
}
unsafe fn colw_ovf_rows_impl(
    unit: &SiftColUnitC,
    col: c_int,
    sel: &SiftColSelC,
    out: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let nw = sel.nwords as usize;
        sift_pg_base::zero::zero_slice(out, nw);
        let mut z = SiftColZoneC::default();
        host_result!(sift_rs_col_zone(unit, col, &mut z))?;
        if !z.has_ovf {
            return Ok(());
        }
        let mut v = SiftColVecC::default();
        host_result!(sift_rs_col_read(unit, col, ptr::null(), &mut v))?;
        if !v.ovf.is_null() {
            for ((d, &sb), &ov) in opt_slice_mut(out, nw)
                .iter_mut()
                .zip(opt_slice(sel.bits, nw))
                .zip(opt_slice(v.ovf, nw))
            {
                *d = sb & ov;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_colw_ovf_rows(
    unit: *const SiftColUnitC,
    col: c_int,
    sel: &SiftColSelC,
    out: *mut u64,
) -> Result<(), SiftError> {
    unsafe { colw_ovf_rows_impl(&*unit, col, sel, out) }
}
unsafe fn colw_apply(
    unit: &SiftColUnitC,
    t: &SiftColWTestC,
    sel: &mut SiftColSelC,
) -> Result<bool, SiftError> {
    unsafe {
        let col = t.pred.col;
        let numw = is_numeric_wide(&*crate::scan::source::ops::sift_col_def(
            unit.src.cast(),
            col,
        ));
        let mut nanp = t.nan_passes;
        let nw = sel.nwords as usize;
        let mut nan = vec![0u64; nw.max(1)];
        if numw {
            colw_ovf_rows_impl(unit, col, sel, nan.as_mut_ptr())?;
        }
        let nn = SiftColPredC {
            col,
            op: SIFT_COL_CMP_NOTNULL as i32,
            nvals: 0,
            vals: ptr::null(),
            collid: 0,
            exc_pass: false,
        };
        let p: *const SiftColPredC = match t.verdict {
            SIFT_COLW_NONE => {
                sift_pg_base::zero::zero_slice(sel.bits, nw);
                sel.count = 0;
                return Ok(false);
            }
            SIFT_COLW_ALL => return Ok(sel.count > 0),
            SIFT_COLW_NAN => {
                sift_pg_base::guard::copy_opt(nan.as_ptr(), sel.bits, nw);
                return Ok(sift_col_sel_count(sel) > 0);
            }
            SIFT_COLW_NONNULL | SIFT_COLW_NONNULL_NONAN => {
                nanp = t.verdict == SIFT_COLW_NONNULL;
                &nn
            }
            SIFT_COLW_SHAPE => return shape_apply_try(unit, t, sel),
            _ => &t.pred,
        };
        let ok = host_out(false, |output, err| {
            sift_rs_col_filter(unit, p, 1, sel, output, err)
        })?;
        if !ok {
            sift_pg_base::zero::zero_slice(sel.bits, nw);
        }
        for (dst, &nan_w) in opt_slice_mut(sel.bits, nw).iter_mut().zip(&nan) {
            *dst = if nanp { *dst | nan_w } else { *dst & !nan_w };
        }
        Ok(sift_col_sel_count(sel) > 0)
    }
}
unsafe fn colw_filter_impl(
    unit: &SiftColUnitC,
    p: &SiftColPredC,
    sel: &mut SiftColSelC,
) -> Result<bool, SiftError> {
    unsafe {
        let col = p.col;
        let r: *mut SiftColSelC = match p.op as u32 {
            SIFT_COL_CMP_ISNULL | SIFT_COL_CMP_NOTNULL => {
                return host_out(false, |output, err| {
                    sift_rs_col_filter_lane(unit, p, sel, output, err)
                });
            }
            SIFT_COL_CMP_SHAPE => {
                let wt = &*((*p.vals).v as *const SiftColWTestC);
                return colw_apply(unit, wt, sel);
            }
            SIFT_COL_CMP_EQ | SIFT_COL_CMP_GT | SIFT_COL_CMP_GE | SIFT_COL_CMP_LT
            | SIFT_COL_CMP_LE => {
                let v = &*p.vals;
                pair_cmp(unit, col, p.op, v.v as i64, v.lo, sel)?
            }
            SIFT_COL_CMP_NE => {
                let v = &*p.vals;
                let lt_ptr = pair_cmp(unit, col, SIFT_COL_CMP_LT as i32, v.v as i64, v.lo, sel)?;
                let gt_ptr = pair_cmp(unit, col, SIFT_COL_CMP_GT as i32, v.v as i64, v.lo, sel)?;
                let (lt, gt) = (&mut *lt_ptr, &*gt_ptr);
                bits_or(lt.bits, gt.bits, lt.nwords as usize);
                lt_ptr
            }
            SIFT_COL_CMP_IN => {
                let acc_ptr = sel_copy_impl(unit, sel)?;
                let acc = &mut *acc_ptr;
                sift_pg_base::zero::zero_slice(acc.bits, acc.nwords as usize);
                for v in opt_slice(p.vals, p.nvals.max(0) as usize) {
                    let one =
                        &*pair_cmp(unit, col, SIFT_COL_CMP_EQ as i32, v.v as i64, v.lo, sel)?;
                    bits_or(acc.bits, one.bits, acc.nwords as usize);
                }
                acc_ptr
            }
            SIFT_COL_CMP_NOTIN => {
                let cur_ptr = sel_copy_impl(unit, sel)?;
                let cur = &mut *cur_ptr;
                for v in opt_slice(p.vals, p.nvals.max(0) as usize) {
                    if cur.count == 0 {
                        break;
                    }
                    let ne = SiftColPredC {
                        col,
                        op: SIFT_COL_CMP_NE as i32,
                        nvals: 1,
                        vals: v,
                        collid: 0,
                        exc_pass: false,
                    };
                    colw_filter_impl(unit, &ne, cur)?;
                }
                cur_ptr
            }
            other => {
                return Err(invariant_err(format!(
                    "sift_col: operator {other} on a wide integer leaf"
                )));
            }
        };
        sel_assign(sel, &*r);
        Ok(sel.count > 0)
    }
}
pub unsafe fn sift_rs_colw_filter(
    unit: *const SiftColUnitC,
    p: &SiftColPredC,
    sel: *mut SiftColSelC,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    *out = unsafe { colw_filter_impl(&*unit, p, &mut *sel)? };
    Ok(())
}
pub unsafe fn sift_rs_colw_prune(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    p: &SiftColPredC,
    keep: *mut u64,
) -> Result<(), SiftError> {
    unsafe { colw_prune_impl(seg, p, keep) }
}
unsafe fn colw_prune_impl(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    p: &SiftColPredC,
    keep: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        if (p.op as u32) == SIFT_COL_CMP_NE || (p.op as u32) == SIFT_COL_CMP_NOTIN {
            return Ok(());
        }
        let mut schema = ptr::null();
        let mut nsb: u32 = 0;
        cseg_meta(&*seg, &mut schema, &mut nsb);
        let prune = |pred: &SiftColPredC, bits: *mut u64| {
            let mut test = SiftCTestC::default();
            let col = (*schema).cols.add(pred.col as usize);
            host_result!(ctest_make_try(col, ptr::null_mut(), pred, &mut test))?;
            cseg_prune_try(seg, pred.col, &test, bits, 0, nsb)
        };
        if (p.op as u32) == SIFT_COL_CMP_ISNULL || (p.op as u32) == SIFT_COL_CMP_NOTNULL {
            return prune(p, keep);
        }
        if (p.op as u32) == SIFT_COL_CMP_SHAPE {
            let mut alt = [ptr::null::<SiftColPredC>(); 2];
            let mut npred: [c_int; 2] = [0; 2];
            let wt = (*p.vals).v as *const SiftColWTestC;
            let nalt: c_int = host_out(0, |nalt, eb| {
                colw_alts_try(wt, alt.as_mut_ptr(), npred.as_mut_ptr(), nalt, eb)
            })?;
            let nwords = crate::abi::ws::col_nwords(nsb as usize);
            let mut any = vec![0u64; nwords.max(8)];
            let mut kept = vec![0u64; nwords.max(8)];
            for a in 0..(nalt as usize) {
                sift_pg_base::guard::copy_opt(keep, kept.as_mut_ptr(), nwords);
                for ap in opt_slice(alt[a], npred[a].max(0) as usize) {
                    prune(ap, kept.as_mut_ptr())?;
                }
                for w in 0..nwords {
                    any[w] |= kept[w];
                }
            }
            if nalt > 0 {
                sift_pg_base::guard::copy_opt(any.as_ptr(), keep, nwords);
            }
            return Ok(());
        }
        let nvals = if (p.op as u32) == SIFT_COL_CMP_IN {
            p.nvals
        } else {
            1
        };
        let cmp_op = if (p.op as u32) == SIFT_COL_CMP_IN {
            SIFT_COL_CMP_EQ as i32
        } else {
            p.op
        };
        for u in 0..nsb {
            if !crate::common::bit_test(keep, u) {
                continue;
            }
            let mut z0 = SiftCZoneC::default();
            let mut z1 = SiftCZoneC::default();
            host_result!(cseg_zone_try(seg, p.col, u, &mut z0))?;
            host_result!(cseg_zone_try(seg, p.col + 1, u, &mut z1))?;
            let wide_zone = |z: &SiftCZoneC| WideZone {
                min: z.min,
                max: z.max,
                nvals: z.nvals,
                nnull: z.nnull,
                flags: z.flags,
            };
            let (wz0, wz1) = (wide_zone(&z0), wide_zone(&z1));
            let any = opt_slice(p.vals, nvals.max(0) as usize)
                .iter()
                .any(|v| wide_zone_keeps(wz0, wz1, cmp_op, v.v as i64, v.lo));
            if !any {
                crate::common::bit_clear(keep, u);
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_col_read_lanes(
    unit: *const SiftColUnitC,
    col: c_int,
    sel: *const SiftColSelC,
    vecs: *mut SiftColVecC,
) -> Result<(), SiftError> {
    unsafe {
        let d = &*crate::scan::source::ops::sift_col_def((*unit).src.cast(), col);
        let nlanes = usize::from(d.lanes).max(1);
        for k in 0..nlanes {
            (host_result!(sift_rs_col_read(unit, col + (k as i32), sel, vecs.add(k))))?;
        }
        Ok(())
    }
}
fn exact_key(def: &SiftColDef, d: usize, v: &mut SiftColValueC) -> Result<bool, SiftError> {
    unsafe {
        *v = FromZeros::new_zeroed();
        if def_is_image(def) {
            let mut lanes: [SiftColValueC; SIFT_COL_MAX_LANES as usize] = FromZeros::new_zeroed();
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
            let (mut len, mut dscale) = (0u32, 0i32);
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
    unsafe {
        let cls = num_class_try(d)?;
        let v_ptr = pg_alloc(mcxt, size_of::<SiftColValueC>(), 8, true)? as *mut SiftColValueC;
        let v = &mut *v_ptr;
        if cls != NC_FINITE {
            t.verdict = SPECIAL_VERDICT[(cls - NC_NAN) as usize][op as usize];
            return Ok(());
        }
        let (sf, fl_hi, fl_lo) =
            numeric_wide_key_try(c_int::from(def.scale), d, SIFT_COL_ROUND_DOWN)?;
        let (sc, ce_hi, ce_lo) =
            numeric_wide_key_try(c_int::from(def.scale), d, SIFT_COL_ROUND_UP)?;
        if op == 0 || op == 1 {
            v.v = fl_hi as usize;
            v.lo = fl_lo;
            if sf == 0 && sc == 0 && fl_hi == ce_hi && fl_lo == ce_lo {
                set_test_pred(t, def, (SIFT_COL_CMP_EQ as i32) + op, 1, v_ptr, op == 1);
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
                v.v = ce_hi as usize;
                v.lo = ce_lo;
            } else {
                v.v = fl_hi as usize;
                v.lo = fl_lo;
            }
            set_test_pred(t, def, (SIFT_COL_CMP_EQ as i32) + op, 1, v_ptr, op >= 4);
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
        let keys_sl = opt_slice_mut(keys, cap);
        for (&is_n, &val) in opt_slice(isnull, nvals as usize)
            .iter()
            .zip(opt_slice(vals, nvals as usize))
        {
            if is_n {
                if notin {
                    t.verdict = SIFT_COLW_NONE;
                    return Ok(());
                }
                continue;
            }
            if numw {
                let cls = num_class_try(val)?;
                nan |= cls == NC_NAN;
            }
            if exact_key(def, val, &mut keys_sl[n as usize])? {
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
                }) as i32,
                n,
                keys,
                if notin { !nan } else { nan },
            );
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsColwTestArgs {
    pub def: *const SiftColDef,
    pub typid: u32,
    pub op: c_int,
    pub nvals: c_int,
    pub vals: *const usize,
    pub isnull: *const bool,
    pub mcxt: *mut HostMemCtx,
    pub t: *mut SiftColWTestC,
}
pub unsafe fn sift_rs_colw_test(
    SiftRsColwTestArgs {
        def,
        typid,
        op,
        nvals,
        vals,
        isnull,
        mcxt,
        t,
    }: SiftRsColwTestArgs,
) -> Result<(), SiftError> {
    unsafe {
        let def_ref = &*def;
        sift_pg_base::zero::zero_slice(t, 1);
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
                }) as i32,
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
            set_test_pred(t_ref, def_ref, (SIFT_COL_CMP_EQ as i32) + op, 1, v, false);
        }
    }
    Ok(())
}
