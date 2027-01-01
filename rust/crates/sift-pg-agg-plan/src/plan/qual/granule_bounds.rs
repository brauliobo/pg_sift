use crate::plan::consts::PG_CATALOG_NAMESPACE;
use crate::plan::expr::lower::sift_agg_cmp_op_of;
use crate::plan::node::ca::{self, RewriteSrc};
use sift_pg_base::pg::{build::PgListBuf, context};

use crate::plan::node::{SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT, cstring_lossy, pg_alloc_cx, pg_list_nth, rs_out, rs_void};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftAggInput;
use sift_agg_vexpr::agg_root::{BoundSlot, agg_bound_merge, agg_range_is_empty, coalesce_fallback_rejects};
use sift_agg_vexpr::datum::{bound_interval_for_cmp, bound_types_compatible, is_bound_type};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_periodic::{CSiftAggBound, CSiftAggRange, CSiftAggRangeSet};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::nodes::OperatorKind;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg::{
    BoolExpr, BoolExprType, CoalesceExpr, Const, Node, NullTest, NullTestType, OpExpr, Param, ParamListInfoData,
    RestrictInfo, ScalarArrayOpExpr, Var,
};

const SIFT_AGG_MAX_BOUNDS: usize = 8;
const SIFT_AGG_MAX_RANGES: usize = 64;

pub(super) fn param_value_res(
    params: Option<PgRef<'_, ParamListInfoData>>,
    p: PgRef<'_, Param>,
) -> Result<Option<(usize, bool)>, SiftError> {
    let Some(params) = params else {
        return Ok(None);
    };
    Ok(ca::param_val(params, p)?.map(|(v, n)| (v as usize, n)))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_param_value(
    params: *mut c_void,
    p: *const c_void,
    value: *mut usize,
    isnull: *mut bool,
) -> bool {
    rs_out(|| unsafe {
        let Some(p_ref) = PgRef::<Param>::from_raw(p.cast()) else {
            return Ok(false);
        };
        let Some((val, null)) = param_value_res(PgRef::from_raw(params.cast()), p_ref)? else {
            return Ok(false);
        };
        *value = val;
        *isnull = null;
        Ok(true)
    })
}

fn bind_param_node_res<'a>(
    n: Option<PgRef<'a, Node>>,
    params: Option<PgRef<'a, ParamListInfoData>>,
) -> Result<crate::pg::NodeOpt<'a>, SiftError> {
    let Some(n) = n else { return Ok(None) };
    let node = ca::rewrite(false, true, true, false, n, PgListRef::NIL, RewriteSrc::Params(params), 3, 0)?;
    Ok(unsafe { PgRef::from_raw(node) })
}

pub unsafe extern "C" fn sift_agg_bind_param_node(n: *mut c_void, params: *mut c_void) -> *mut c_void {
    rs_out(|| unsafe { bind_param_node_res(PgRef::from_raw(n.cast()), PgRef::from_raw(params.cast())) }).as_ptr().cast()
}

pub unsafe extern "C" fn sift_agg_bind_params(spec_ptr: *mut CSiftAggSpec, params: *mut ParamListInfoData) {
    unsafe {
        rs_void(|| {
            let Some(params) = PgRef::from_raw(params) else {
                return Ok(());
            };
            let p = Some(params);
            let spec = &mut *spec_ptr;
            spec.vqual = bind_param_node_res(PgRef::from_raw(spec.vqual.cast()), p)?.as_ptr().cast();
            spec.filter = bind_param_node_res(PgRef::from_raw(spec.filter.cast()), p)?.as_ptr().cast();
            spec.text_queries = bind_param_node_res(PgRef::from_raw(spec.text_queries.cast()), p)?.as_ptr().cast();
            spec.topk_count = bind_param_node_res(PgRef::from_raw(spec.topk_count.cast()), p)?.as_ptr().cast();
            spec.skip = bind_param_node_res(PgRef::from_raw(spec.skip.cast()), p)?.as_ptr().cast();
            let cx = context(ptr::null_mut());
            let mut pgexpr = PgListBuf::<sift_pg_base::pg::borrow::PgListRef<'_, sift_abi::PgNode>>::new_in(cx);
            for item in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgList>(spec.pgexpr.cast()) {
                let e0 = bind_param_node_res(
                    PgRef::from_raw(pg_list_nth(crate::pg::planner_list(&item.cast()), 0)?.as_ptr().cast()),
                    p,
                )?;
                let pair = PgListBuf::list_in(
                    cx,
                    &[
                        e0,
                        PgRef::from_raw(
                            pg_list_nth(crate::pg::planner_list(&item.cast()), 1)?.as_ptr().cast::<sift_abi::PgNode>(),
                        ),
                    ],
                )?;
                pgexpr.push(pair)?;
            }
            spec.pgexpr = pgexpr.into_list().as_ptr().cast();
            if !spec.ext.is_null() {
                let ext = &mut *spec.ext;
                ext.r#where = bind_param_node_res(PgRef::from_raw(ext.r#where.cast()), p)?.as_ptr().cast();
                ext.heap_where = bind_param_node_res(PgRef::from_raw(ext.heap_where.cast()), p)?.as_ptr().cast();
                ext.test_quals = bind_param_node_res(PgRef::from_raw(ext.test_quals.cast()), p)?.as_ptr().cast();
                ext.elem_where = bind_param_node_res(PgRef::from_raw(ext.elem_where.cast()), p)?.as_ptr().cast();
            }
            Ok(())
        });
    }
}

struct BoundCtx<'a> {
    relid: u32,
    params: Option<PgRef<'a, ParamListInfoData>>,
    input: Option<&'a SiftAggInput>,
}

fn unwrap_rinfo<'a>(n: PgRef<'a, Node>) -> PgRef<'a, Node> {
    n.cast::<RestrictInfo>().and_then(PgRef::clause).unwrap_or(n)
}

fn bound_operand(c: &BoundCtx<'_>, e: PgRef<'_, Node>, vartype: u32) -> Result<Option<i64>, SiftError> {
    let (d, isnull, t) = if let Some(cn) = e.cast::<Const>() {
        (cn.constvalue(), cn.constisnull(), cn.consttype())
    } else if let Some(pm) = e.cast::<Param>() {
        let Some((val, null)) = param_value_res(c.params, pm)? else {
            return Ok(None);
        };
        (val, null, pm.paramtype())
    } else {
        return Ok(None);
    };
    if isnull || !bound_types_compatible(vartype, t) {
        return Ok(None);
    }
    Ok(Some(ca::integer_val(t, d as u64)?))
}

fn bound_add(
    c: &BoundCtx<'_>,
    var: PgRef<'_, Var>,
    bounds: &mut [CSiftAggBound],
    n: &mut i32,
    has_lo: bool,
    lo: i64,
    has_hi: bool,
    hi: i64,
) -> Result<(), SiftError> {
    if var.varno() as u32 != c.relid || var.varlevelsup() != 0 || var.varattno() <= 0 || !is_bound_type(var.vartype()) {
        return Ok(());
    }
    let Some(input) = c.input else {
        return Ok(());
    };
    let (slot, err_flag) = ca::add_var(input, var)?;
    if slot < 0 || err_flag != 0 {
        return Ok(());
    }
    let mut tmp = [BoundSlot::default(); SIFT_AGG_MAX_BOUNDS];
    let cur = (*n).clamp(0, SIFT_AGG_MAX_BOUNDS as i32) as usize;
    for (dst, src) in tmp.iter_mut().zip(bounds.iter()).take(cur) {
        *dst = BoundSlot {
            slot: src.slot,
            has_lo: src.has_lo,
            has_hi: src.has_hi,
            lo: src.lo,
            hi: src.hi,
            isnull: src.isnull,
        };
    }
    let mut new_n = cur;
    agg_bound_merge(&mut tmp, &mut new_n, slot, has_lo, lo, has_hi, hi);
    for (dst, src) in bounds.iter_mut().zip(&tmp).take(new_n) {
        *dst = CSiftAggBound {
            slot: src.slot,
            has_lo: src.has_lo,
            has_hi: src.has_hi,
            lo: src.lo,
            hi: src.hi,
            isnull: src.isnull,
        };
    }
    *n = new_n as i32;
    Ok(())
}

fn op_name_and_ns(opno: u32) -> Result<(Option<String>, u32), SiftError> {
    let a = ca::column_op(1, 0, opno, 0, 0, 0)?;
    let name =
        (!a.arg2.is_null()).then(|| unsafe { sift_pg_base::cstr::cstr_lossy(a.arg2.cast::<c_char>()) }.into_owned());
    let b = ca::column_op(1, 0, 0, 0, a.oid1, 0)?;
    Ok((name, b.oid2))
}

fn bound_of_op(
    c: &BoundCtx<'_>,
    op: PgRef<'_, OpExpr>,
    bounds: &mut [CSiftAggBound],
    n: &mut i32,
) -> Result<(), SiftError> {
    let args = op.args();
    if args.len() != 2 {
        return Ok(());
    }
    let (Some(name), PG_CATALOG_NAMESPACE) = op_name_and_ns(op.opno())? else {
        return Ok(());
    };
    let cname = cstring_lossy(&name);
    let mut cmp = 0i32;
    if !unsafe { sift_agg_cmp_op_of(cname.as_ptr(), &mut cmp) } {
        return Ok(());
    }
    let (Some(l), Some(r)) = (args.get(0), args.get(1)) else {
        return Ok(());
    };
    let swapped = l.cast::<Var>().is_none() && l.cast::<CoalesceExpr>().is_none();
    let (lhs, rhs) = if swapped { (r, l) } else { (l, r) };
    let (var, v) = if let Some(var) = lhs.cast::<Var>() {
        let Some(v) = bound_operand(c, rhs, var.vartype())? else {
            return Ok(());
        };
        (var, v)
    } else if let Some(coal) = lhs.cast::<CoalesceExpr>() {
        let cargs = coal.args();
        if cargs.len() != 2 {
            return Ok(());
        }
        let (Some(var), Some(a1)) = (cargs.get(0).and_then(PgRef::cast::<Var>), cargs.get(1)) else {
            return Ok(());
        };
        let (Some(v), Some(d)) = (bound_operand(c, rhs, var.vartype())?, bound_operand(c, a1, var.vartype())?) else {
            return Ok(());
        };
        let ecmp = if swapped {
            match cmp {
                SCMP_LT => SCMP_GT,
                SCMP_LE => SCMP_GE,
                SCMP_GT => SCMP_LT,
                SCMP_GE => SCMP_LE,
                x => x,
            }
        } else {
            cmp
        };
        if !coalesce_fallback_rejects(ecmp, d, v) {
            return Ok(());
        }
        (var, v)
    } else {
        return Ok(());
    };
    if let Some((has_lo, lo, has_hi, hi)) = bound_interval_for_cmp(cmp, swapped, v) {
        bound_add(c, var, bounds, n, has_lo, lo, has_hi, hi)?;
    }
    Ok(())
}

fn scalar_array_ints<'a>(
    c: &BoundCtx<'a>,
    sa: PgRef<'a, ScalarArrayOpExpr>,
) -> Result<Option<(PgRef<'a, Var>, &'a [i64])>, SiftError> {
    if !sa.use_or() {
        return Ok(None);
    }
    let (Some(name), _) = op_name_and_ns(sa.opno())? else {
        return Ok(None);
    };
    if name != "=" {
        return Ok(None);
    }
    let args = sa.args();
    let (Some(var), Some(arr_n)) = (args.get(0).and_then(PgRef::cast::<Var>), args.get(1)) else {
        return Ok(None);
    };
    if !is_bound_type(var.vartype()) {
        return Ok(None);
    }
    let Some(vals) = ca::array_ints(arr_n, var.vartype(), c.params, c.input)? else {
        return Ok(None);
    };
    Ok(Some((var, vals)))
}

fn bounds_of_res(
    c: &BoundCtx<'_>,
    raw_clause: PgRef<'_, Node>,
    bounds: &mut [CSiftAggBound],
    n: &mut i32,
) -> Result<(), SiftError> {
    let clause = unwrap_rinfo(raw_clause);
    if let Some(op) = clause.cast::<OpExpr>() {
        bound_of_op(c, op, bounds, n)?;
    } else if let Some(sa) = clause.cast::<ScalarArrayOpExpr>() {
        if let Some((var, values)) = scalar_array_ints(c, sa)?
            && !values.is_empty()
        {
            bound_add(c, var, bounds, n, true, values[0], true, values[values.len() - 1])?;
        }
    } else if let Some(be) = clause.cast::<BoolExpr>()
        && be.boolop() == BoolExprType::NOT_EXPR
        && be.args().len() == 1
        && let Some((OperatorKind::Distinct, de)) = be.args().get(0).and_then(PgRef::operator)
        && de.args().len() == 2
        && let (Some(name), PG_CATALOG_NAMESPACE) = op_name_and_ns(de.opno())?
        && name == "="
        && let (Some(l), Some(r)) = (de.args().get(0), de.args().get(1))
    {
        let (var_n, other) = if l.cast::<Var>().is_none() { (r, l) } else { (l, r) };
        if let Some(var) = var_n.cast::<Var>()
            && let Some(v) = bound_operand(c, other, var.vartype())?
        {
            bound_add(c, var, bounds, n, true, v, true, v)?;
        }
    }
    Ok(())
}

pub unsafe extern "C" fn sift_agg_bounds_of(
    clause: *const c_void,
    relid: u32,
    params: *mut c_void,
    input: *mut c_void,
    n: *mut c_int,
    bound: *mut CSiftAggBound,
) {
    unsafe {
        rs_void(|| {
            let Some(cl) = PgRef::from_raw(clause.cast()) else {
                return Ok(());
            };
            let c = BoundCtx {
                relid,
                params: PgRef::from_raw(params.cast()),
                input: input.cast::<SiftAggInput>().as_ref(),
            };
            let bslice = sift_pg_base::guard::opt_slice_mut(bound, SIFT_AGG_MAX_BOUNDS);
            bounds_of_res(&c, cl, bslice, &mut *n)
        });
    }
}

fn range_add(out: &mut CSiftAggRangeSet, r: &CSiftAggRange) -> bool {
    if r.nbounds == 0 || out.nranges >= SIFT_AGG_MAX_RANGES as i32 {
        return false;
    }
    let nb = (r.nbounds as usize).min(SIFT_AGG_MAX_BOUNDS);
    let mut tmp = [BoundSlot::default(); SIFT_AGG_MAX_BOUNDS];
    for (dst, src) in tmp.iter_mut().zip(&r.bound).take(nb) {
        *dst = BoundSlot {
            slot: src.slot,
            has_lo: src.has_lo,
            has_hi: src.has_hi,
            lo: src.lo,
            hi: src.hi,
            isnull: src.isnull,
        };
    }
    if !agg_range_is_empty(&tmp[..nb]) {
        let ranges = unsafe { crate::plan::bridge::support::output_slots(out.range, SIFT_AGG_MAX_RANGES) };
        ranges[out.nranges as usize].write(*r);
        out.nranges += 1;
    }
    true
}

fn zero_range() -> CSiftAggRange {
    CSiftAggRange {
        nbounds: 0,
        bound: [CSiftAggBound { slot: 0, has_lo: false, has_hi: false, lo: 0, hi: 0, isnull: false };
            SIFT_AGG_MAX_BOUNDS],
    }
}
fn ranges_of(c: &BoundCtx<'_>, raw_d: PgRef<'_, Node>, out: &mut CSiftAggRangeSet) -> Result<bool, SiftError> {
    let d = unwrap_rinfo(raw_d);
    if let Some(be) = d.cast::<BoolExpr>()
        && be.boolop() == BoolExprType::OR_EXPR
    {
        for item in be.args().iter().flatten() {
            if !ranges_of(c, item, out)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if let Some(sa) = d.cast::<ScalarArrayOpExpr>() {
        let Some((var, values)) = scalar_array_ints(c, sa)? else {
            return Ok(false);
        };
        let cnt = values.len();
        if (out.nranges as usize) + cnt > SIFT_AGG_MAX_RANGES {
            let mut r = zero_range();
            if cnt > 0 {
                bound_add(c, var, &mut r.bound, &mut r.nbounds, true, values[0], true, values[values.len() - 1])?;
            }
            return Ok(range_add(out, &r));
        }
        for &v in values {
            let mut r = zero_range();
            bound_add(c, var, &mut r.bound, &mut r.nbounds, true, v, true, v)?;
            if !range_add(out, &r) {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    let mut r = zero_range();
    let mut items = Vec::new();
    if let Some(be) = d.cast::<BoolExpr>()
        && be.boolop() == BoolExprType::AND_EXPR
    {
        items.extend(be.args().iter().flatten());
    } else {
        items.push(d);
    }
    for arg in items {
        if let Some(nt) = arg.cast::<NullTest>()
            && nt.nulltesttype() == NullTestType::IS_NULL
            && !nt.argisrow()
            && let Some(var) = nt.arg().and_then(PgRef::cast::<Var>)
        {
            bound_add(c, var, &mut r.bound, &mut r.nbounds, false, 0, false, 0)?;
            continue;
        }
        bounds_of_res(c, arg, &mut r.bound, &mut r.nbounds)?;
    }
    Ok(range_add(out, &r))
}

fn range_set_of(
    keep: McxtRef<'_>,
    raw_clause: PgRef<'_, Node>,
    null_test: bool,
    relid: u32,
    params: Option<PgRef<'_, ParamListInfoData>>,
    input: Option<&SiftAggInput>,
    out: &mut CSiftAggRangeSet,
) -> Result<bool, SiftError> {
    let clause = unwrap_rinfo(raw_clause);
    let ok = if null_test {
        clause.cast::<NullTest>().is_some()
    } else {
        clause.cast::<BoolExpr>().is_some_and(|b| b.boolop() == BoolExprType::OR_EXPR)
    };
    if !ok {
        return Ok(false);
    }
    let arr = pg_alloc_cx(keep, SIFT_AGG_MAX_RANGES * size_of::<CSiftAggRange>(), align_of::<CSiftAggRange>(), false)?
        .into_raw()
        .cast::<CSiftAggRange>();
    *out = CSiftAggRangeSet { nranges: 0, range: arr, periodic: false };
    let c = BoundCtx { relid, params, input };
    ranges_of(&c, clause, out)
}

fn range_entry(
    keep: McxtRef<'_>,
    clause: Option<PgRef<'_, Node>>,
    null_test: bool,
    c: BoundCtx<'_>,
    out: Option<&mut CSiftAggRangeSet>,
) -> bool {
    let (Some(cl), Some(out)) = (clause, out) else { return false };
    rs_out(|| range_set_of(keep, cl, null_test, c.relid, c.params, c.input, out))
}

pub unsafe extern "C" fn sift_agg_or_ranges_of(
    keep: *mut c_void,
    clause: *const c_void,
    relid: u32,
    params: *mut c_void,
    input: *mut c_void,
    out: *mut CSiftAggRangeSet,
) -> bool {
    unsafe {
        range_entry(
            McxtRef::from_raw(keep.cast()),
            PgRef::from_raw(clause.cast()),
            false,
            BoundCtx { relid, params: PgRef::from_raw(params.cast()), input: input.cast::<SiftAggInput>().as_ref() },
            out.as_mut(),
        )
    }
}

pub unsafe extern "C" fn sift_agg_null_range_of(
    keep: *mut c_void,
    clause: *const c_void,
    relid: u32,
    params: *mut c_void,
    input: *mut c_void,
    out: *mut CSiftAggRangeSet,
) -> bool {
    unsafe {
        range_entry(
            McxtRef::from_raw(keep.cast()),
            PgRef::from_raw(clause.cast()),
            true,
            BoundCtx { relid, params: PgRef::from_raw(params.cast()), input: input.cast::<SiftAggInput>().as_ref() },
            out.as_mut(),
        )
    }
}

pub unsafe extern "C" fn sift_agg_ranges_of(
    keep: *mut c_void,
    clause: *const c_void,
    relid: u32,
    params: *mut c_void,
    input: *mut c_void,
    out: *mut CSiftAggRangeSet,
) -> bool {
    rs_out(|| unsafe {
        let Some(cl_raw) = PgRef::from_raw(clause.cast()) else {
            return Ok(false);
        };
        let (keep_cx, params_ref, input_ref, out_ref) = (
            McxtRef::from_raw(keep.cast()),
            PgRef::from_raw(params.cast()),
            input.cast::<SiftAggInput>().as_ref(),
            &mut *out,
        );
        let cl = unwrap_rinfo(cl_raw);
        if range_set_of(keep_cx, cl, false, relid, params_ref, input_ref, out_ref)? {
            return Ok(true);
        }
        let Some(input_ref) = input_ref else {
            return Ok(false);
        };
        ca::ranges(keep_cx, cl, relid, params_ref, input_ref, out_ref)
    })
}
