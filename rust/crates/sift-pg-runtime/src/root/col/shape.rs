use crate::f1::leaf::b3_exports;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::root::col::abi::{
    SIFT_COL_CMP_IN, SIFT_COL_CMP_NOTNULL, SIFT_COL_SHAPE_INET, SIFT_COL_SHAPE_PREDS, SIFT_COL_SHAPE_RANGE,
    SIFT_COLW_SHAPE, SiftColDef, SiftColPred, SiftColSel, SiftColValue, SiftColWTest,
};
use crate::root::filter::host_alloc_typed;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::handles::SiftColUnit;
use sift_col_am::shape::{
    CIDROID, COLW_R_ELEM, COLW_R_LOWER_INC, COLW_R_UNARY, DATEOID, INETOID, INT4OID, INT8OID, NET_W6, RangeBounds,
    SPAN_FIT, ShapePlan, ShapePredSpec, TIMESTAMPOID, TIMESTAMPTZOID, bitmap_andnot_into, bitmap_or_into,
    build_inet_plan, build_range_plan, build_unary_plan, filter_parity_bits, inet_v4_host_bits, net_node,
};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps, McxtRef, borrow::PgRef};
use sift_pg_col::host::types::SiftColVecC;
#[repr(C)]
struct SiftColShape<'a> {
    nalt: c_int,
    npred: [c_int; 2],
    pred: [[SiftColPred; SIFT_COL_SHAPE_PREDS]; 2],
    val: [[SiftColValue; SIFT_COL_SHAPE_PREDS]; 2],
    anc: [SiftColValue; (NET_W6 as usize) + 1],
    decide_all: bool,
    decide_rows: bool,
    fn_info: Option<PgRef<'a, sift_pg_sys::pg::FmgrInfo>>,
    operand: usize,
    unary: bool,
    negate: bool,
    parity: c_int,
}
use crate::col::types::{
    SiftFlip7ShapeRangeDeserArgs, sift_flip7_shape_decide, sift_flip7_shape_elem_key, sift_flip7_shape_fmgr_init,
    sift_flip7_shape_inet_info, sift_flip7_shape_range_deser, sift_flip7_shape_range_elem_oid,
};
/// The rows of one granule that a shape test reads.
#[derive(Clone, Copy)]
struct Unit<'a>(&'a SiftColUnit);
impl<'a> Unit<'a> {
    fn shape(self, col: c_int) -> c_int {
        let unit = unsafe { &*ptr::from_ref(self.0).cast::<sift_pg_col::host::types::SiftColUnitC>() };
        unsafe {
            (*crate::f1::scan::source::ops::sift_col_def(unit.src_ref().map_or(ptr::null_mut(), |p| p.as_ptr()), col))
                .shape()
        }
    }
    fn filter(self, preds: &[SiftColPred], rows: &mut SiftColSel) -> bool {
        let unit = ptr::from_ref(self.0).cast();
        unsafe {
            b3_exports::sift_col_filter(
                &*unit,
                opt_slice(preds.as_ptr().cast(), preds.len()),
                &mut *ptr::from_mut(rows).cast(),
            )
        }
    }
    fn copy(self, rows: &SiftColSel) -> &'a mut SiftColSel {
        let unit = ptr::from_ref(self.0).cast();
        unsafe { &mut *ptr::from_mut(b3_exports::sift_colw_sel_copy(&*unit, &*ptr::from_ref(rows).cast())).cast() }
    }
    fn empty_copy(self, rows: &SiftColSel) -> &'a mut SiftColSel {
        let copy = self.copy(rows);
        words_mut(copy).fill(0);
        copy
    }
    fn overflow_rows(self, col: c_int, rows: &SiftColSel, out: &mut SiftColSel) {
        let (unit, rows) = (ptr::from_ref(self.0).cast(), ptr::from_ref(rows).cast());
        unsafe { b3_exports::sift_colw_ovf_rows(&*unit, col, &*rows, words_mut(out)) };
    }
    fn integers(self, col: c_int, rows: &SiftColSel) -> &'a [i64] {
        let mut vec = SiftColVecC::default();
        unsafe {
            b3_exports::sift_col_read(ptr::from_ref(self.0).cast(), col, ptr::from_ref(rows).cast(), &mut vec);
            opt_slice(vec.i, rows.count as usize)
        }
    }
}
fn words(rows: &SiftColSel) -> &[u64] {
    unsafe { opt_slice(rows.bits, rows.nwords as usize) }
}
fn words_mut(rows: &mut SiftColSel) -> &mut [u64] {
    unsafe { opt_slice_mut(rows.bits, rows.nwords as usize) }
}
fn recount(rows: &mut SiftColSel) -> u32 {
    rows.count = sift_simd::bits::bits_count(words(rows)) as u32;
    rows.count
}
const fn pred(col: c_int, op: c_int, nvals: c_int, vals: *const SiftColValue) -> SiftColPred {
    SiftColPred { col, op, nvals, vals, collid: 0, exc_pass: false }
}
const fn not_null(col: c_int) -> SiftColPred {
    pred(col, SIFT_COL_CMP_NOTNULL as c_int, 0, ptr::null())
}
fn materialize_plan(sh: &mut SiftColShape<'_>, wt: &mut SiftColWTest, plan: &ShapePlan) {
    wt.verdict = plan.verdict;
    sh.nalt = plan.nalt as i32;
    sh.decide_all = plan.decide_all;
    sh.decide_rows = plan.decide_rows;
    sh.unary = plan.unary;
    sh.negate = plan.negate;
    sh.parity = plan.parity;
    for (i, &node) in plan.anc.iter().enumerate() {
        sh.anc[i] = SiftColValue::from_i64(node);
    }
    let anc_ptr = sh.anc.as_ptr();
    for alt in 0..2 {
        sh.npred[alt] = plan.alts[alt].len() as i32;
        for (k, &spec) in plan.alts[alt].iter().enumerate() {
            sh.pred[alt][k] = match spec {
                ShapePredSpec::Scalar { col, op, key } => {
                    sh.val[alt][k] = SiftColValue::from_i64(key);
                    pred(col, op, 1, &raw const sh.val[alt][k])
                }
                ShapePredSpec::NotNull { col } => not_null(col),
                ShapePredSpec::Ancestors { col, count } => pred(col, SIFT_COL_CMP_IN as c_int, count as c_int, anc_ptr),
            };
        }
    }
}
pub(crate) fn sift_col_shape_of(typid: u32) -> c_int {
    if typid == INETOID || typid == CIDROID {
        return SIFT_COL_SHAPE_INET;
    }
    let elem = unsafe {
        pg_global::result_out(0, |out| {
            *out = sift_flip7_shape_range_elem_oid(typid)?;
            Ok(())
        })
    };
    match elem {
        INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID => SIFT_COL_SHAPE_RANGE,
        _ => 0,
    }
}
/// # Safety
/// `d` is a range datum.
unsafe fn range_bounds(d: usize) -> Result<RangeBounds, SiftError> {
    let mut b = RangeBounds::default();
    unsafe {
        sift_flip7_shape_range_deser(SiftFlip7ShapeRangeDeserArgs {
            d,
            empty: &mut b.empty,
            lo_inf: &mut b.lo_inf,
            lo_inc: &mut b.lo_inc,
            lo_val: &mut b.lo,
            hi_inf: &mut b.hi_inf,
            hi_inc: &mut b.hi_inc,
            hi_val: &mut b.hi,
        })
    }?;
    Ok(b)
}
/// The family, the prefix length and the address of a network value.
///
/// # Safety
/// `d` is an `inet` or `cidr` datum.
unsafe fn network(d: usize) -> Result<(bool, i32, u64), SiftError> {
    let (mut is_v4, mut bits, mut prefix) = (true, 0i32, 0u64);
    unsafe { sift_flip7_shape_inet_info(d, &mut is_v4, &mut bits, &mut prefix) }?;
    Ok((is_v4, bits, prefix))
}
pub unsafe fn sift_col_range_span(d: usize, first: *mut i64, last: *mut i64) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            if let Some(span) = range_bounds(d)?.span() {
                (*first, *last) = span;
                *out = true;
            }
            Ok(())
        })
    }
}
/// # Safety
/// `d` is a datum of the type of `def`.
unsafe fn shape_values(def: &SiftColDef, d: usize, vals: &mut [SiftColValue]) -> Result<(), SiftError> {
    let [_, first, last, ..] = vals else {
        return Ok(());
    };
    let (start, end) = if def.shape() == SIFT_COL_SHAPE_RANGE {
        unsafe { range_bounds(d) }?.span().unzip()
    } else {
        let (is_v4, bits, prefix) = unsafe { network(d) }?;
        (Some(net_node(is_v4, prefix, bits).0), is_v4.then(|| inet_v4_host_bits(prefix, bits)))
    };
    let overflow = start.is_none();
    for (lane, v) in [(first, start), (last, end)] {
        match v {
            Some(v) => lane.v.i = v,
            None => (lane.isnull, lane.overflow) = (true, lane.overflow || overflow),
        }
    }
    Ok(())
}
pub unsafe extern "C" fn sift_col_shape_values(def: *const SiftColDef, d: usize, v: *mut SiftColValue) {
    unsafe {
        pg_global::result(|| def.as_ref().map_or(Ok(()), |def| shape_values(def, d, opt_slice_mut(v, 3))));
    }
}
/// # Safety
/// `operand` is a datum of the type that `op` compares a `typid` value with.
unsafe fn shape_plan(def: &SiftColDef, typid: u32, op: c_int, operand: usize) -> Result<ShapePlan, SiftError> {
    let col = def.id as i32;
    if op >= COLW_R_UNARY {
        let elem = if op >= COLW_R_LOWER_INC { sift_flip7_shape_range_elem_oid(typid)? } else { 0 };
        return Ok(build_unary_plan(col, elem, op));
    }
    unsafe {
        if def.shape() == SIFT_COL_SHAPE_INET {
            let (is_v4, bits, prefix) = network(operand)?;
            return Ok(build_inet_plan(col, op, is_v4, bits, prefix));
        }
        if op == COLW_R_ELEM {
            let v = sift_flip7_shape_elem_key(typid, operand)?;
            let fits = v > -SPAN_FIT && v < SPAN_FIT;
            return Ok(build_range_plan(col, op, fits, false, v.wrapping_mul(2), v.wrapping_mul(2)));
        }
        let bounds = range_bounds(operand)?;
        let span = bounds.span();
        let (first, last) = span.unwrap_or_default();
        Ok(build_range_plan(col, op, span.is_some(), bounds.empty, first, last))
    }
}
pub unsafe extern "C" fn sift_col_shape_test(
    def: *const SiftColDef,
    typid: u32,
    op: c_int,
    operand: usize,
    mcxt: *mut HostMemCtx,
    t: *mut SiftColWTest,
) {
    unsafe {
        pg_global::result(|| {
            let (Some(def), Some(wt)) = (def.as_ref(), t.as_mut()) else {
                return Ok(());
            };
            let sh_ptr = host_alloc_typed::<SiftColShape<'_>>(mcxt, 1, true);
            let Some(sh) = sh_ptr.as_mut() else {
                return Ok(());
            };
            sh.operand = operand;
            sh.fn_info = Some(sift_flip7_shape_fmgr_init(op, McxtRef::from_raw(mcxt))?);
            wt.shape = sh_ptr.cast();
            wt.pred.col = def.id as i32;
            materialize_plan(sh, wt, &shape_plan(def, typid, op, operand)?);
            Ok(())
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colw_alts(
    t: *const SiftColWTest,
    alt: *mut *const SiftColPred,
    npred: *mut c_int,
) -> c_int {
    unsafe {
        let (Some(wt), alt_sl, npred_sl) = (t.as_ref(), opt_slice_mut(alt, 2), opt_slice_mut(npred, 2)) else {
            return 0;
        };
        if wt.verdict != SIFT_COLW_SHAPE || wt.shape.is_null() || alt_sl.len() < 2 || npred_sl.len() < 2 {
            return 0;
        }
        let sh = &*wt.shape.cast::<SiftColShape<'_>>();
        if sh.decide_all {
            return 0;
        }
        let n = (sh.nalt as usize).min(2);
        for ((dst_a, dst_n), (src_p, &src_n)) in
            alt_sl.iter_mut().zip(npred_sl.iter_mut()).zip(sh.pred.iter().zip(sh.npred.iter())).take(n)
        {
            *dst_a = src_p.as_ptr();
            *dst_n = src_n;
        }
        sh.nalt
    }
}
fn sel_or_into(dst: &mut SiftColSel, src: &SiftColSel) {
    bitmap_or_into(words_mut(dst), words(src));
    recount(dst);
}
fn sel_andnot_into(dst: &mut SiftColSel, src: &SiftColSel) {
    bitmap_andnot_into(words_mut(dst), words(src));
    recount(dst);
}
fn parity_rows(unit: Unit<'_>, sh: &SiftColShape<'_>, rows: &mut SiftColSel) {
    if rows.count > 0 {
        filter_parity_bits(unit.integers(sh.parity, rows), sh.negate, words_mut(rows));
        recount(rows);
    }
}
/// Splits `rows` into those that the lanes prove to pass and those that the operator itself must decide.
fn split_rows<'a>(
    unit: Unit<'a>,
    sh: &SiftColShape<'_>,
    col: c_int,
    rows: &mut SiftColSel,
) -> (&'a mut SiftColSel, &'a mut SiftColSel) {
    let (pass, open) = (unit.empty_copy(rows), unit.empty_copy(rows));
    if sh.decide_all {
        if unit.filter(&[not_null(col)], rows) {
            words_mut(open).copy_from_slice(words(rows));
        }
        return (pass, open);
    }
    for (preds, &n) in sh.pred.iter().zip(&sh.npred).take(sh.nalt as usize) {
        let one = unit.copy(rows);
        if unit.filter(&preds[..n as usize], one) {
            sel_or_into(pass, one);
        }
    }
    if unit.shape(col) == SIFT_COL_SHAPE_RANGE {
        unit.overflow_rows(col + 1, rows, open);
        sel_andnot_into(pass, open);
    }
    if sh.parity != 0 {
        parity_rows(unit, sh, pass);
    }
    if sh.decide_rows {
        sel_or_into(open, pass);
        words_mut(pass).fill(0);
    }
    (pass, open)
}
fn shape_apply(unit: Unit<'_>, wt: &SiftColWTest, sh: &SiftColShape<'_>, rows: &mut SiftColSel) -> bool {
    let col = wt.pred.col;
    if sh.nalt == 1 && !sh.decide_all && !sh.decide_rows && unit.shape(col) == SIFT_COL_SHAPE_INET {
        if !unit.filter(&sh.pred[0][..sh.npred[0] as usize], rows) {
            words_mut(rows).fill(0);
        }
        return recount(rows) > 0;
    }
    let (pass, open) = split_rows(unit, sh, col, rows);
    if recount(open) > 0 {
        unsafe {
            pg_global::result(|| {
                let info = sh.fn_info.ok_or_else(|| SiftError::invariant("missing shape function"))?;
                sift_flip7_shape_decide(unit.0, col, info, sh.operand, sh.unary, sh.negate, open)
            })
        };
    }
    sel_or_into(pass, open);
    words_mut(rows).copy_from_slice(words(pass));
    recount(rows) > 0
}
pub unsafe extern "C" fn sift_col_shape_apply(
    unit: *const SiftColUnit,
    t: *const SiftColWTest,
    sel: *mut SiftColSel,
) -> bool {
    unsafe {
        let (Some(unit), Some(wt), Some(rows)) = (unit.as_ref(), t.as_ref(), sel.as_mut()) else {
            return false;
        };
        wt.shape.cast::<SiftColShape<'_>>().as_ref().is_some_and(|sh| shape_apply(Unit(unit), wt, sh, rows))
    }
}
