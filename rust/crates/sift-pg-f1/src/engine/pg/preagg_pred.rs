use crate::abi::pg_req::{
    F1A_TAG_BOOL_EXPR as TAG_BOOL_EXPR, F1A_TAG_CONST as TAG_CONST, F1A_TAG_NULL_TEST as TAG_NULL_TEST,
    F1A_TAG_OPER_EXPR as TAG_OPER_EXPR, F1A_TAG_RESTRICT_INFO as TAG_RESTRICT_INFO, F1A_TAG_SAO_EXPR as TAG_SAO_EXPR,
    F1A_TAG_VAR as TAG_VAR,
};
use crate::abi::pg_req::{ParallelJson, ParallelPlanner};
use crate::abi::ws::SiftF1ScanC;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::engine::pg::cal_key::{CalendarTest, SiftSrcFoldArgsC, leaf_int, leaf_plain};
use crate::engine::pred::Pred;
use crate::engine::{
    F1P_AND, F1P_ANY, F1P_CAL, F1P_NOTNULL, F1P_NULL, F1P_OR, JSON_LEAF_ATTR_BASE, SAGG_COUNT_STAR, SCV_CODE, SF1O_EQ,
    SF1O_NE, SF1P_CMP, sift_agg_vatt_is_held, sift_agg_vatt_is_member, sift_agg_vatt_is_type, sift_agg_vatt_leaf,
};
use crate::execution_kernels::agg_abi::CSiftAggSpec;
use crate::host::sift_agg_spec_cubeable;
use crate::leaf::pg;
use crate::leaf::reader_vtables::SiftF1ReaderOpsC;
use crate::root::pg_callbacks::{list_pair, rel_meta_info};
use crate::root::scan_sample_exports::sift_rs_eng_pred_cmp_op_name;
use crate::store_run::{reader_for, sift_f1_att_leaf};
use core::ffi::c_int;
use sift_abi::HostRel;
use sift_abi::acc::Acc;
use sift_abi::ffi::CSiftI128;
use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_agg_exec::cube_approx::{CSiftAggLinear, sift_agg_linear_fits, sift_agg_linear_sum};
use sift_pg_agg_exec::misc::sift_agg_exact_float;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg::Node;
#[inline]
fn pred_int_like(t: u32) -> bool {
    t == INT2OID || t == INT4OID || t == INT8OID
}
#[inline]
fn pred_comparable(vt: u32, ct: u32) -> bool {
    (pred_int_like(vt) && pred_int_like(ct))
        || (vt == ct && matches!(vt, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID | BOOLOID))
}
fn pred_cmp_op(opno: u32) -> Result<c_int, SiftError> {
    unsafe {
        let r = sift_pg_base::pg::pg_try_call(|| sift_pg_agg_exec::abi::pg_sys::get_opname(opno))?;
        Ok(sift_rs_eng_pred_cmp_op_name((!r.is_null()).then(|| core::ffi::CStr::from_ptr(r.cast()))))
    }
}
pub(crate) fn heap_att_leaf_impl<'a>(
    index: &HostRel,
    lay: &'a SiftSrcLayoutC,
    att: c_int,
) -> Result<Option<&'a SiftSrcLeafC>, SiftError> {
    unsafe {
        let im = rel_meta_info(index)?;
        for (i, &k) in opt_slice(im.indkey, im.natts as usize).iter().enumerate() {
            if i32::from(k) == att {
                return Ok(sift_f1_att_leaf(lay, (i + 1) as c_int));
            }
        }
        Ok(None)
    }
}
fn pred_qual_leaf<'a>(
    host: &HostRel,
    lay: &'a SiftSrcLayoutC,
    att: c_int,
) -> Result<Option<&'a SiftSrcLeafC>, SiftError> {
    unsafe {
        let hm = rel_meta_info(host)?;
        if hm.indrelid == 0 {
            if att <= hm.natts { Ok(sift_f1_att_leaf(lay, att)) } else { Ok(None) }
        } else {
            heap_att_leaf_impl(host, lay, att)
        }
    }
}
fn pred_null_leaf<'a>(
    host: &HostRel,
    lay: &'a SiftSrcLayoutC,
    att: c_int,
) -> Result<Option<&'a SiftSrcLeafC>, SiftError> {
    if att >= JSON_LEAF_ATTR_BASE {
        let is_special = sift_agg_vatt_is_type(att) || sift_agg_vatt_is_held(att) || sift_agg_vatt_is_member(att);
        if is_special {
            return Ok(None);
        }
        let jl = sift_agg_vatt_leaf(att);
        return Ok(sift_f1_att_leaf(lay, JSON_LEAF_ATTR_BASE + jl));
    }
    pred_qual_leaf(host, lay, att)
}
fn pred_str_test(lr: &SiftSrcLeafC, vt: u32, ct: u32, collid: u32, det: bool, op: c_int) -> bool {
    leaf_plain(lr)
        && lr.vtype == SCV_CODE
        && !lr.astext
        && vt == TEXTOID
        && ct == TEXTOID
        && collid != 0
        && ((op != SF1O_EQ && op != SF1O_NE) || det)
}
/// The elements of an array constant that are not null.
unsafe fn array_elements(array: u64) -> Result<Vec<u64>, SiftError> {
    unsafe {
        let rd = pg::datum_get_array_type_p(array, true)?;
        let n = rd.6.max(0) as usize;
        let values: *const u64 = rd.4.cast();
        let (values, nulls) = (opt_slice(values, n), opt_slice(rd.5.cast::<bool>(), n));
        Ok(values.iter().zip(nulls).filter(|&(_, &null)| !null).map(|(&value, _)| value).collect())
    }
}
unsafe fn text_constant(datum: u64) -> Result<Vec<u8>, SiftError> {
    unsafe {
        let (data, len) = pg::scan_datum_get_text_pp(datum)?;
        Ok(opt_slice(data.cast::<u8>(), len as usize).to_vec())
    }
}
fn leaf_pred_of(host: &HostRel, lay: &SiftSrcLayoutC, clause: PgRef<'_, Node>) -> Result<Option<Pred>, SiftError> {
    unsafe {
        let ni = pg::inspect_node(Some(clause)).unwrap_or_default();
        if ni.0 == TAG_NULL_TEST {
            if ni.4 {
                return Ok(None);
            }
            let vi = pg::inspect_node(ni.3).unwrap_or_default();
            if vi.0 != TAG_VAR || vi.7 != 1 || vi.9 != 0 || vi.8 <= 0 {
                return Ok(None);
            }
            let leaf = pred_null_leaf(host, lay, vi.8)?.filter(|l| !l.wide && !l.lossy);
            let kind = if ni.5 { F1P_NULL } else { F1P_NOTNULL };
            return Ok(leaf.map(|l| Pred { kind, leaf: l.id, ..Pred::default() }));
        }
        let args = ni.args();
        if (ni.0 != TAG_OPER_EXPR && ni.0 != TAG_SAO_EXPR) || args.len() != 2 {
            return Ok(None);
        }
        let of_array = ni.0 == TAG_SAO_EXPR;
        if of_array && (!ni.4 || pred_cmp_op(ni.1)? != SF1O_EQ) {
            return Ok(None);
        }
        let Some((vi, ki)) = comparison_args(args) else { return Ok(None) };
        let op = if of_array { 0 } else { pred_cmp_op(ni.1)? };
        let Some(lr) = pred_qual_leaf(host, lay, vi.8)?.filter(|_| of_array || op != 0) else { return Ok(None) };
        let kind = if of_array { F1P_ANY } else { SF1P_CMP };
        let pred = Pred { kind, leaf: lr.id, op, ..Pred::default() };
        let typid = if of_array { pg::get_element_type(ki.1)? } else { ki.1 };
        if pred_str_test(lr, vi.1, typid, ni.2, ni.5, if of_array { SF1O_EQ } else { op }) {
            let datums = if of_array { array_elements(ki.6)? } else { vec![ki.6] };
            let texts = datums.into_iter().map(|datum| text_constant(datum)).collect::<Result<_, _>>()?;
            return Ok(Some(Pred { texts: Some(texts), collation: if of_array { 0 } else { ni.2 }, ..pred }));
        }
        if !pred_comparable(vi.1, typid) || !leaf_int(lr) {
            return Ok(None);
        }
        if !of_array {
            return Ok(Some(Pred { val: pg::int_key(typid, ki.6)?, ..pred }));
        }
        let elements = array_elements(ki.6)?.into_iter();
        let set = elements.map(|datum| pg::int_key(typid, datum)).collect::<Result<_, _>>()?;
        Ok(Some(Pred { set, ..pred }))
    }
}
fn cal_pred_of(host: &HostRel, lay: &SiftSrcLayoutC, clause: PgRef<'_, Node>) -> Result<Option<Pred>, SiftError> {
    unsafe {
        let clause_ptr: *mut sift_abi::PgNode = clause.as_ptr().cast();
        let rv = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 5, p0: clause_ptr).try_run()?;
        if !rv.b0 || { crate::pg::list_len(rv.p1.cast()) as i32 } != 1 {
            return Ok(None);
        }
        let vars = rv.p1;
        let v0 = crate::pg::list_nth::<sift_abi::PgNode>(vars.cast(), 0).unwrap_or(core::ptr::null_mut());
        let vi = pg::inspect_node(sift_pg_base::pg::borrow::PgRef::from_raw(v0.cast())).unwrap_or_default();
        if vi.0 != TAG_VAR || vi.7 != 1 || vi.9 != 0 || vi.8 <= 0 {
            return Ok(None);
        }
        let Some(lr) = pred_qual_leaf(host, lay, vi.8)?.filter(|l| leaf_int(*l)) else { return Ok(None) };
        let ret = sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::exprType(clause_ptr.cast()))?;
        let rvol =
            sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::contain_volatile_functions(clause_ptr.cast()))?;
        let rpw = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 0, i32s_2: 1, p0: clause_ptr).try_run()?;
        if ret != BOOLOID || rvol || rpw.b0 {
            return Ok(None);
        }
        let rrn = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 4, p0: clause_ptr, p1: vars).try_run()?;
        let e = rrn.p2;
        let cells = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 1, p0: e).try_run()?.i32s_3;
        if cells == 0 {
            return Ok(None);
        }
        let cx = crate::root::pg_callbacks::cur_mcxt();
        let rop = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 3, p0: cx, p1: e, u32s_0: lr.typid).try_run()?;
        let calendar = Some(CalendarTest::new(&*rop.p3.cast(), lr.typid, cells));
        Ok(Some(Pred { kind: F1P_CAL, leaf: lr.id, calendar, ..Pred::default() }))
    }
}
fn pred_and_of(host: &HostRel, lay: &SiftSrcLayoutC, clause: PgRef<'_, Node>) -> Result<Option<Pred>, SiftError> {
    let ni = unsafe { pg::inspect_node(Some(clause)) }.unwrap_or_default();
    if !(ni.0 == TAG_BOOL_EXPR && ni.4) {
        return leaf_pred_of(host, lay, clause);
    }
    compound_pred(ni.args(), F1P_AND, |arg| leaf_pred_of(host, lay, arg))
}
/// The test that `clause` makes on a leaf of `host`, or none when stored groups cannot answer it.
pub(crate) fn pred_of(
    host: &HostRel,
    lay: &SiftSrcLayoutC,
    mut clause: PgRef<'_, Node>,
) -> Result<Option<Pred>, SiftError> {
    let mut ni = unsafe { pg::inspect_node(Some(clause)) }.unwrap_or_default();
    if ni.0 == TAG_RESTRICT_INFO {
        let Some(inner) = ni.3 else { return Ok(None) };
        clause = inner;
        ni = unsafe { pg::inspect_node(Some(clause)) }.unwrap_or_default();
    }
    if ni.0 == TAG_BOOL_EXPR && ni.5 {
        return compound_pred(ni.args(), F1P_OR, |arg| pred_and_of(host, lay, arg));
    }
    match leaf_pred_of(host, lay, clause)? {
        Some(pred) => Ok(Some(pred)),
        None => cal_pred_of(host, lay, clause),
    }
}
/// The tests of all `quals`, or none when stored groups cannot answer one of them.
pub(crate) fn preds_of(
    host: &HostRel,
    lay: &SiftSrcLayoutC,
    quals: PgListRef<'_, Node>,
) -> Result<Option<Vec<Pred>>, SiftError> {
    quals.iter().flatten().map(|qual| pred_of(host, lay, qual)).collect()
}
/// The aggregate of a sum `mul * x + add`, or none when it does not fit its type.
pub(crate) fn linear_acc(linear: &CSiftAggLinear, n: i64, sum: i128, lo: i64, hi: i64) -> Option<Acc> {
    if n == 0 {
        return Some(Acc::default());
    }
    let mut total = CSiftI128::default();
    let fits = unsafe {
        sift_agg_linear_fits(linear, lo, hi) && sift_agg_linear_sum(linear, CSiftI128::from(sum), n, &mut total)
    };
    fits.then(|| Acc { n, v0: total.lo, v1: total.hi, ..Acc::default() })
}
pub(crate) fn sift_f1_sum_acc(is_float: bool, n: i64, isum: i128, fsum: f64, o: &mut Acc) {
    o.n = n;
    if n == 0 {
        return;
    }
    if is_float && !sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed) {
        *o = sift_abi::acc::Acc::of_f64_sum(fsum, n);
    } else if is_float {
        o.v0 = fsum.to_bits();
        o.v1 = 0;
    } else {
        o.v0 = isum as u64;
        o.v1 = (isum >> 64) as i64;
    }
}
pub(super) unsafe fn count_only_reader(
    a: &SiftSrcFoldArgsC,
    scan: Option<&SiftF1ScanC>,
) -> Option<&'static SiftF1ReaderOpsC> {
    unsafe {
        let spec = &*a.spec.cast::<CSiftAggSpec>();
        if a.is_table
            || a.emit.is_some()
            || !a.star.is_null()
            || !a.gate.is_null()
            || a.stats.is_null()
            || !sift_agg_spec_cubeable(a.spec.cast(), false, false, false)
            || spec.keys.count() != 0
            || spec.constant_groups
            || spec.vqual_prune_n != (crate::pg::list_len(spec.vqual.cast()) as i32)
            || spec.calls.count() != 1
        {
            return None;
        }
        let a0 = &spec.calls[0];
        if a0.kind != SAGG_COUNT_STAR || a0.fclause != 0 {
            return None;
        }
        if let Some(sc) = scan {
            if !sc.keep.is_null() || !sc.bridge.is_null() || sc.ntypes > 0 || sc.tid_range {
                return None;
            }
        }
        Some(reader_for(a.is_table))
    }
}
pub(super) unsafe fn count_clauses(a: &SiftSrcFoldArgsC) -> impl Iterator<Item = Option<PgRef<'_, Node>>> {
    unsafe {
        let spec = &*a.spec.cast::<CSiftAggSpec>();
        PgListRef::from_raw(spec.vqual.cast()).iter().chain(PgListRef::from_raw(a.quals.cast()))
    }
}
pub(crate) fn binary_args(args: PgListRef<'_, Node>) -> (pg::NodeInfo<'_>, pg::NodeInfo<'_>) {
    let (a0, a1) = unsafe { list_pair(sift_pg_base::pg::borrow::PgListRef::from_raw(args.as_ptr().cast())) };
    let vi = unsafe { pg::inspect_node(sift_pg_base::pg::borrow::PgRef::from_raw(a0.cast())) }.unwrap_or_default();
    let ki = unsafe { pg::inspect_node(sift_pg_base::pg::borrow::PgRef::from_raw(a1.cast())) }.unwrap_or_default();
    (vi, ki)
}
fn comparison_args(args: PgListRef<'_, Node>) -> Option<(pg::NodeInfo<'_>, pg::NodeInfo<'_>)> {
    let (vi, ki) = binary_args(args);
    if vi.0 != TAG_VAR || vi.7 != 1 || vi.9 != 0 || vi.8 <= 0 || ki.0 != TAG_CONST || ki.4 {
        return None;
    }
    Some((vi, ki))
}
/// The tests of `args` joined by `kind`, or none when they are on different leaves.
fn compound_pred(
    args: PgListRef<'_, Node>,
    kind: c_int,
    mut child: impl FnMut(PgRef<'_, Node>) -> Result<Option<Pred>, SiftError>,
) -> Result<Option<Pred>, SiftError> {
    let mut kids: Vec<Pred> = Vec::new();
    for arg in args.iter().flatten() {
        match child(arg)? {
            Some(kid) if kids.first().is_none_or(|first| first.leaf == kid.leaf) => kids.push(kid),
            _ => return Ok(None),
        }
    }
    let leaf = kids.first().map_or(0, |first| first.leaf);
    Ok(Some(Pred { kind, leaf, kids, ..Pred::default() }))
}
