use crate::abi::ws::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE,
    SIFT_COL_CMP_LT, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL, SIFT_COL_CMP_SHAPE,
    SIFT_COL_ROUND_DOWN, SIFT_COL_ROUND_UP, SIFT_COLW_ALL, SIFT_COLW_IN, SIFT_COLW_ISNULL, SIFT_COLW_NAN,
    SIFT_COLW_NONE, SIFT_COLW_NONNULL, SIFT_COLW_NONNULL_NONAN, SIFT_COLW_NOTIN, SIFT_COLW_NOTNULL, SIFT_COLW_PRED,
    SIFT_COLW_SHAPE, SIFT_COLW_SHAPE_FIRST, SiftColSelC, SiftColUnitC, SiftColVecC, SiftColWTestC, SiftColZoneC,
    ctest_make_try, datum_values_try, def_is_image, def_is_wide, interval_lanes_try, num_class_try, numeric_image_try,
    numeric_wide_key_try, shape_alternatives, shape_apply_try, shape_test_try, sift_col_sel_count, sift_rs_col_filter,
    sift_rs_col_filter_lane, sift_rs_col_read, sift_rs_col_sel_alloc, sift_rs_col_zone,
};
use crate::common::host_out;
use crate::common::invariant_err;
use crate::core::SiftCZoneC;
use crate::core::ctest::{SiftCTestC, SiftColPredC};
use crate::seg::{hooks::seg_checked, prune::prune_units, segment::Segment, zone_prune::leaf_zone};
use crate::table::col::api::SiftColDef;
use crate::table::col::dict::SiftColValueC;
use core::ffi::c_int;
use core::ptr;
use sift_abi::col::{SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_INTERVAL, SIFT_COLT_MONEY, SIFT_COLT_NUMERIC};
use sift_col_api::format::SIFT_COL_MAX_LANES;
use sift_f1_col::wide_num::{WideZone, wide_zone_keeps};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::mem::alloc_typed_in;
use sift_pg_base::zero::FromZeros;
const NC_FINITE: c_int = 0;
const NC_NAN: c_int = 1;
const SPECIAL_VERDICT: [[c_int; 6]; 3] = [
    [SIFT_COLW_NAN, SIFT_COLW_NONNULL_NONAN, SIFT_COLW_NONNULL_NONAN, SIFT_COLW_NONNULL, SIFT_COLW_NONE, SIFT_COLW_NAN],
    [SIFT_COLW_NONE, SIFT_COLW_NONNULL, SIFT_COLW_NONNULL_NONAN, SIFT_COLW_NONNULL_NONAN, SIFT_COLW_NAN, SIFT_COLW_NAN],
    [SIFT_COLW_NONE, SIFT_COLW_NONNULL, SIFT_COLW_NONE, SIFT_COLW_NONE, SIFT_COLW_NONNULL, SIFT_COLW_NONNULL],
];
#[inline]
fn is_wide_int(d: &SiftColDef) -> bool {
    def_is_wide(d) && d.store == SIFT_COLS_INT
}
#[inline]
fn is_numeric_wide(d: &SiftColDef) -> bool {
    d.col_type == SIFT_COLT_NUMERIC && d.store == SIFT_COLS_INT && d.lanes == 2
}
pub fn sift_colw_is_wide_pred(d: &SiftColDef, p: &SiftColPredC) -> bool {
    p.op as u32 == SIFT_COL_CMP_SHAPE || is_wide_int(d)
}
fn union(dst: &mut SiftColSelC, src: &SiftColSelC) {
    unsafe {
        let n = dst.nwords as usize;
        for (d, s) in opt_slice_mut(dst.bits, n).iter_mut().zip(opt_slice(src.bits, n)) {
            *d |= *s;
        }
    }
}
pub(crate) fn sift_rs_colw_sel_copy(unit: &SiftColUnitC, base: &SiftColSelC) -> Result<SiftColSelC, SiftError> {
    let mut sel = SiftColSelC::default();
    unsafe {
        host_result!(sift_rs_col_sel_alloc(&*unit.src.cast(), base.n, &mut sel))?;
        sift_pg_base::guard::copy_opt(base.bits, sel.bits, base.nwords as usize);
    }
    sel.count = base.count;
    Ok(sel)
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
        let p = SiftColPredC { col: leaf, op, nvals: 1, vals: &v, collid: 0, exc_pass: false };
        host_out(false, |output, err| sift_rs_col_filter_lane(unit, &p, sel, output, err))?;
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
) -> Result<SiftColSelC, SiftError> {
    unsafe {
        let mut b = sift_rs_colw_sel_copy(unit, base)?;
        let strict = if (op as u32) == SIFT_COL_CMP_GE {
            SIFT_COL_CMP_GT as i32
        } else if (op as u32) == SIFT_COL_CMP_LE {
            SIFT_COL_CMP_LT as i32
        } else {
            op
        };
        lane_filter(unit, col, SIFT_COL_CMP_EQ as i32, hi, &mut b)?;
        lane_filter(unit, col + 1, op, lo, &mut b)?;
        if (op as u32) == SIFT_COL_CMP_EQ {
            return Ok(b);
        }
        let mut a = sift_rs_colw_sel_copy(unit, base)?;
        lane_filter(unit, col, strict, hi, &mut a)?;
        union(&mut a, &b);
        sift_col_sel_count(&mut a);
        Ok(a)
    }
}
unsafe fn sel_assign(dst: &mut SiftColSelC, src: &SiftColSelC) {
    unsafe {
        sift_pg_base::guard::copy_opt(src.bits, dst.bits, dst.nwords as usize);
        sift_col_sel_count(dst);
    }
}
pub(crate) unsafe fn colw_ovf_rows_impl(
    unit: &SiftColUnitC,
    col: c_int,
    sel: &SiftColSelC,
    out: &mut [u64],
) -> Result<(), SiftError> {
    unsafe {
        let nw = sel.nwords as usize;
        let mut z = SiftColZoneC::default();
        host_result!(sift_rs_col_zone(unit, col, &mut z))?;
        if !z.has_ovf {
            return Ok(());
        }
        let mut v = SiftColVecC::default();
        host_result!(sift_rs_col_read(unit, col, ptr::null(), &mut v))?;
        if !v.ovf.is_null() {
            for ((d, &sb), &ov) in out.iter_mut().zip(opt_slice(sel.bits, nw)).zip(opt_slice(v.ovf, nw)) {
                *d = sb & ov;
            }
        }
        Ok(())
    }
}
unsafe fn colw_apply(unit: &SiftColUnitC, t: &SiftColWTestC, sel: &mut SiftColSelC) -> Result<bool, SiftError> {
    unsafe {
        let col = t.pred.col;
        let numw = is_numeric_wide(&*crate::scan::source::ops::sift_col_def(unit.src.cast(), col));
        let mut nanp = t.nan_passes;
        let nw = sel.nwords as usize;
        let mut nan = vec![0u64; nw.max(1)];
        if numw {
            colw_ovf_rows_impl(unit, col, sel, &mut nan)?;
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
        let ok = host_out(false, |output, err| sift_rs_col_filter(unit, p, 1, sel, output, err))?;
        if !ok {
            sift_pg_base::zero::zero_slice(sel.bits, nw);
        }
        for (dst, &nan_w) in opt_slice_mut(sel.bits, nw).iter_mut().zip(&nan) {
            *dst = if nanp { *dst | nan_w } else { *dst & !nan_w };
        }
        Ok(sift_col_sel_count(sel) > 0)
    }
}
pub(crate) unsafe fn colw_filter_impl(
    unit: &SiftColUnitC,
    p: &SiftColPredC,
    sel: &mut SiftColSelC,
) -> Result<bool, SiftError> {
    unsafe {
        let col = p.col;
        let r = match p.op as u32 {
            SIFT_COL_CMP_ISNULL | SIFT_COL_CMP_NOTNULL => {
                return host_out(false, |output, err| sift_rs_col_filter_lane(unit, p, sel, output, err));
            }
            SIFT_COL_CMP_SHAPE => {
                let wt = &*((*p.vals).v as *const SiftColWTestC);
                return colw_apply(unit, wt, sel);
            }
            SIFT_COL_CMP_EQ | SIFT_COL_CMP_GT | SIFT_COL_CMP_GE | SIFT_COL_CMP_LT | SIFT_COL_CMP_LE => {
                let v = &*p.vals;
                pair_cmp(unit, col, p.op, v.v as i64, v.lo, sel)?
            }
            SIFT_COL_CMP_NE => {
                let v = &*p.vals;
                let mut lt = pair_cmp(unit, col, SIFT_COL_CMP_LT as i32, v.v as i64, v.lo, sel)?;
                let gt = pair_cmp(unit, col, SIFT_COL_CMP_GT as i32, v.v as i64, v.lo, sel)?;
                union(&mut lt, &gt);
                lt
            }
            SIFT_COL_CMP_IN => {
                let mut acc = sift_rs_colw_sel_copy(unit, sel)?;
                sift_pg_base::zero::zero_slice(acc.bits, acc.nwords as usize);
                for v in opt_slice(p.vals, p.nvals.max(0) as usize) {
                    let one = pair_cmp(unit, col, SIFT_COL_CMP_EQ as i32, v.v as i64, v.lo, sel)?;
                    union(&mut acc, &one);
                }
                acc
            }
            SIFT_COL_CMP_NOTIN => {
                let mut cur = sift_rs_colw_sel_copy(unit, sel)?;
                for v in opt_slice(p.vals, p.nvals.max(0) as usize) {
                    if cur.count == 0 {
                        break;
                    }
                    let ne =
                        SiftColPredC { col, op: SIFT_COL_CMP_NE as i32, nvals: 1, vals: v, collid: 0, exc_pass: false };
                    colw_filter_impl(unit, &ne, &mut cur)?;
                }
                cur
            }
            other => {
                return Err(invariant_err(format!("sift_col: operator {other} on a wide integer leaf")));
            }
        };
        sel_assign(sel, &r);
        Ok(sel.count > 0)
    }
}
pub(crate) unsafe fn sift_rs_colw_prune(seg: Segment<'_>, p: &SiftColPredC, keep: &mut [u64]) -> Result<(), SiftError> {
    unsafe {
        if (p.op as u32) == SIFT_COL_CMP_NE || (p.op as u32) == SIFT_COL_CMP_NOTIN {
            return Ok(());
        }
        let nsb = seg.nsb;
        let prune = |pred: &SiftColPredC, bits: &mut [u64]| {
            let mut test = SiftCTestC::default();
            let col = &seg.columns()[pred.col as usize];
            host_result!(ctest_make_try(col, ptr::null_mut(), pred, &mut test))?;
            seg_checked(seg, |s| prune_units(s, pred.col, &test, bits, 0..nsb, &mut [], true))
        };
        if (p.op as u32) == SIFT_COL_CMP_ISNULL || (p.op as u32) == SIFT_COL_CMP_NOTNULL {
            return prune(p, keep);
        }
        if (p.op as u32) == SIFT_COL_CMP_SHAPE {
            let test = &*((*p.vals).v as *const SiftColWTestC);
            let nwords = crate::abi::ws::col_nwords(nsb as usize);
            let mut any = vec![0u64; nwords.max(8)];
            let mut kept = vec![0u64; nwords.max(8)];
            let alternatives = shape_alternatives(test)?;
            for alternative in &alternatives {
                kept[..nwords].copy_from_slice(keep);
                for ap in *alternative {
                    prune(ap, &mut kept[..nwords])?;
                }
                for w in 0..nwords {
                    any[w] |= kept[w];
                }
            }
            if !alternatives.is_empty() {
                keep.copy_from_slice(&any[..nwords]);
            }
            return Ok(());
        }
        let nvals = if (p.op as u32) == SIFT_COL_CMP_IN { p.nvals } else { 1 };
        let cmp_op = if (p.op as u32) == SIFT_COL_CMP_IN { SIFT_COL_CMP_EQ as i32 } else { p.op };
        for u in 0..nsb {
            let word = &mut keep[(u >> 6) as usize];
            let bit = 1u64 << (u & 63);
            if *word & bit == 0 {
                continue;
            }
            let z0 = seg_checked(seg, |s| leaf_zone(s, p.col, u))?;
            let z1 = seg_checked(seg, |s| leaf_zone(s, p.col + 1, u))?;
            let wide_zone =
                |z: &SiftCZoneC| WideZone { min: z.min, max: z.max, nvals: z.nvals, nnull: z.nnull, flags: z.flags };
            let (wz0, wz1) = (wide_zone(&z0), wide_zone(&z1));
            let any = opt_slice(p.vals, nvals.max(0) as usize)
                .iter()
                .any(|v| wide_zone_keeps(wz0, wz1, cmp_op, v.v as i64, v.lo));
            if !any {
                *word &= !bit;
            }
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
        let (d_st, d_hi, d_lo) = numeric_wide_key_try(c_int::from(def.scale), d, SIFT_COL_ROUND_DOWN)?;
        if d_st != 0 {
            return Ok(false);
        }
        let (u_st, u_hi, u_lo) = numeric_wide_key_try(c_int::from(def.scale), d, SIFT_COL_ROUND_UP)?;
        v.v = d_hi as usize;
        v.lo = d_lo;
        Ok(u_st == 0 && d_hi == u_hi && d_lo == u_lo)
    }
}
fn set_test_pred(t: &mut SiftColWTestC, def: &SiftColDef, op: c_int, vals: &[SiftColValueC], nan_passes: bool) {
    t.verdict = SIFT_COLW_PRED;
    t.pred = SiftColPredC {
        col: c_int::from(def.id),
        op,
        nvals: vals.len() as c_int,
        vals: if vals.is_empty() { ptr::null() } else { vals.as_ptr() },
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
    mcxt: McxtRef<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let cls = num_class_try(d)?;
        let v_ptr = alloc_typed_in::<SiftColValueC>(mcxt.as_ptr(), 1, true)?;
        let v = &mut *v_ptr;
        if cls != NC_FINITE {
            t.verdict = SPECIAL_VERDICT[(cls - NC_NAN) as usize][op as usize];
            return Ok(());
        }
        let (sf, fl_hi, fl_lo) = numeric_wide_key_try(c_int::from(def.scale), d, SIFT_COL_ROUND_DOWN)?;
        let (sc, ce_hi, ce_lo) = numeric_wide_key_try(c_int::from(def.scale), d, SIFT_COL_ROUND_UP)?;
        if op == 0 || op == 1 {
            v.v = fl_hi as usize;
            v.lo = fl_lo;
            if sf == 0 && sc == 0 && fl_hi == ce_hi && fl_lo == ce_lo {
                set_test_pred(t, def, (SIFT_COL_CMP_EQ as i32) + op, core::slice::from_ref(v), op == 1);
            } else {
                t.verdict = if op == 0 { SIFT_COLW_NONE } else { SIFT_COLW_NONNULL };
            }
            return Ok(());
        }
        let side = if op == 2 || op == 5 { sc } else { sf };
        if side != 0 {
            t.verdict = if op == 2 || op == 3 {
                if side > 0 { SIFT_COLW_NONNULL_NONAN } else { SIFT_COLW_NONE }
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
            set_test_pred(t, def, (SIFT_COL_CMP_EQ as i32) + op, core::slice::from_ref(v), op >= 4);
        }
        Ok(())
    }
}
unsafe fn list_test(
    t: &mut SiftColWTestC,
    def: &SiftColDef,
    notin: bool,
    vals: &[usize],
    isnull: &[bool],
    mcxt: McxtRef<'_>,
) -> Result<(), SiftError> {
    unsafe {
        if vals.is_empty() {
            t.verdict = if notin { SIFT_COLW_ALL } else { SIFT_COLW_NONE };
            return Ok(());
        }
        let mut n: c_int = 0;
        let mut nan = false;
        let numw = is_numeric_wide(def);
        let keys = alloc_typed_in::<SiftColValueC>(mcxt.as_ptr(), vals.len(), true)?;
        let keys_sl = opt_slice_mut(keys, vals.len());
        for (&is_n, &val) in isnull.iter().zip(vals) {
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
                if nan { SIFT_COLW_NONNULL_NONAN } else { SIFT_COLW_NONNULL }
            } else if nan {
                SIFT_COLW_NAN
            } else {
                SIFT_COLW_NONE
            };
        } else {
            set_test_pred(
                t,
                def,
                (if notin { SIFT_COL_CMP_NOTIN } else { SIFT_COL_CMP_IN }) as i32,
                &keys_sl[..n as usize],
                if notin { !nan } else { nan },
            );
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_colw_test(
    def_ref: &SiftColDef,
    typid: u32,
    op: c_int,
    vals: &[usize],
    isnull: &[bool],
    mcxt: McxtRef<'_>,
    t_ref: &mut SiftColWTestC,
) -> Result<(), SiftError> {
    unsafe {
        t_ref.pred.col = c_int::from(def_ref.id);
        if op >= SIFT_COLW_SHAPE_FIRST && isnull.first() == Some(&true) {
            t_ref.verdict = SIFT_COLW_NONE;
        } else if op >= SIFT_COLW_SHAPE_FIRST {
            let d = vals.first().copied().unwrap_or(0);
            host_result!(shape_test_try(def_ref, typid, op, d, mcxt.as_ptr(), t_ref))?;
        } else if op == SIFT_COLW_ISNULL || op == SIFT_COLW_NOTNULL {
            set_test_pred(
                t_ref,
                def_ref,
                (if op == SIFT_COLW_ISNULL { SIFT_COL_CMP_ISNULL } else { SIFT_COL_CMP_NOTNULL }) as i32,
                &[],
                op == SIFT_COLW_NOTNULL,
            );
        } else if op == SIFT_COLW_IN || op == SIFT_COLW_NOTIN {
            list_test(t_ref, def_ref, op == SIFT_COLW_NOTIN, vals, isnull, mcxt)?;
        } else if isnull[0] {
            t_ref.verdict = SIFT_COLW_NONE;
        } else if is_numeric_wide(def_ref) {
            numeric_cmp_test(t_ref, def_ref, op, vals[0], mcxt)?;
        } else {
            let v = alloc_typed_in::<SiftColValueC>(mcxt.as_ptr(), 1, true)?;
            let _ = exact_key(def_ref, vals[0], &mut *v)?;
            set_test_pred(t_ref, def_ref, (SIFT_COL_CMP_EQ as i32) + op, core::slice::from_ref(&*v), false);
        }
    }
    Ok(())
}
