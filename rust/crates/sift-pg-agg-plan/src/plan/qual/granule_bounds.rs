use crate::hooks::pg_fields;
use crate::plan::consts::PG_CATALOG_NAMESPACE;
use crate::plan::expr::lower::sift_agg_cmp_op_of;
use crate::plan::node::ca::{self, Request};
use crate::plan::node::explain::cstr_owned;
use crate::plan::node::snapshot;
use crate::plan::node::{
    SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT, cstring_lossy, pg_alloc_cx, pg_lappend, pg_list_len,
    pg_list_make2, pg_list_nth, rs_out, rs_void,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::handles::ParamListInfoData;
use sift_agg_vexpr::agg_root::{
    BoundSlot, agg_bound_merge, agg_range_is_empty, coalesce_fallback_rejects,
};
use sift_agg_vexpr::datum::{bound_interval_for_cmp, bound_types_compatible, is_bound_type};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_periodic::{CSiftAggBound, CSiftAggRange, CSiftAggRangeSet};
use sift_pg_core::sys::crt::host_cb as native_ast;
const SIFT_AGG_MAX_BOUNDS: usize = 8;
const SIFT_AGG_MAX_RANGES: usize = 64;
/* ---- 2. WHERE granule bound extractors & Param binding ---- */
fn param_value_res(
    params: *mut sift_abi::PgNode,
    p: *const sift_abi::PgNode,
) -> Result<Option<(usize, bool)>, SiftError> {
    if params.is_null() {
        return Ok(None);
    }
    let a = ca::Param {
        arg0: params,
        arg1: p.cast_mut(),
        ..Default::default()
    }
    .run()?;
    Ok(a.flag0.then_some((a.value0 as usize, a.flag1)))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_param_value(
    params: *mut c_void,
    p: *const c_void,
    value: *mut usize,
    isnull: *mut bool,
) -> bool {
    rs_out(|| {
        let Some((val, null)) = param_value_res(params.cast(), p.cast())? else {
            return Ok(false);
        };
        unsafe {
            *value = val;
            *isnull = null;
        }
        Ok(true)
    })
}
fn bind_param_node_res(
    n: *mut sift_abi::PgNode,
    params: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    let mut a = ca::Rewrite::default();
    a.flag1 = true;
    a.flag2 = true;
    a.oid1 = 3;
    a.arg0 = n;
    a.arg2 = params;
    a.execute()?;
    Ok(a.arg3)
}
pub unsafe extern "C" fn sift_agg_bind_param_node(
    n: *mut c_void,
    params: *mut c_void,
) -> *mut c_void {
    rs_out(|| bind_param_node_res(n.cast(), params.cast())).cast()
}
pub unsafe extern "C" fn sift_agg_bind_params(
    spec_ptr: *mut CSiftAggSpec,
    params: *mut ParamListInfoData,
) {
    let params: *mut sift_abi::PgNode = params.cast();
    unsafe {
        rs_void(|| {
            if params.is_null() {
                return Ok(());
            }
            let spec = &mut *spec_ptr;
            spec.vqual = bind_param_node_res(spec.vqual.cast(), params)?.cast();
            spec.filter = bind_param_node_res(spec.filter.cast(), params)?.cast();
            spec.text_queries = bind_param_node_res(spec.text_queries.cast(), params)?.cast();
            spec.topk_count = bind_param_node_res(spec.topk_count.cast(), params)?.cast();
            spec.skip = bind_param_node_res(spec.skip.cast(), params)?.cast();
            let npg = pg_list_len(spec.pgexpr.cast())?;
            let mut pgexpr = ptr::null_mut();
            for i in 0..npg {
                let item = pg_list_nth(spec.pgexpr.cast(), i)?;
                let e0 = bind_param_node_res(pg_list_nth(item.cast(), 0)?, params)?;
                let e1 = pg_list_nth(item.cast(), 1)?;
                let pair = pg_list_make2(e0, e1)?;
                pgexpr = pg_lappend(pgexpr, pair.cast())?.cast();
            }
            spec.pgexpr = pgexpr.cast();
            if !spec.ext.is_null() {
                let ext = &mut *spec.ext;
                ext.r#where = bind_param_node_res(ext.r#where.cast(), params)?.cast();
                ext.heap_where = bind_param_node_res(ext.heap_where.cast(), params)?.cast();
                ext.test_quals = bind_param_node_res(ext.test_quals.cast(), params)?.cast();
                ext.elem_where = bind_param_node_res(ext.elem_where.cast(), params)?.cast();
            }
            Ok(())
        });
    }
}
struct BoundCtx {
    relid: u32,
    params: *mut sift_abi::PgNode,
    input: *mut sift_abi::PgNode,
}
fn unwrap_rinfo(n: *const sift_abi::PgNode) -> Result<*const sift_abi::PgNode, SiftError> {
    let a = snapshot::expression(n.cast_mut())?;
    Ok(a.clause)
}
fn bound_operand(
    c: &BoundCtx,
    e: *const sift_abi::PgNode,
    vartype: u32,
) -> Result<Option<i64>, SiftError> {
    let tag = pg_fields::tag(e as *const _);
    let (d, isnull, t) = if tag == 2 {
        let pk = pg_fields::const_info(e as *const _);
        let ca = snapshot::expression(e.cast_mut())?;
        (
            ca.value as usize,
            (pk >> 32) != 0,
            (pk & 0xffff_ffff) as u32,
        )
    } else if tag == 3 {
        let Some((val, null)) = param_value_res(c.params, e)? else {
            return Ok(None);
        };
        let pk = native_ast::param(e as *const _);
        (val, null, (pk >> 32) as u32)
    } else {
        return Ok(None);
    };
    if isnull || !bound_types_compatible(vartype, t) {
        return Ok(None);
    }
    let mut a = ca::Integer::default();
    a.oid1 = t;
    a.value0 = d as u64;
    a.execute()?;
    Ok(Some(a.number0))
}
struct BoundAddArgs<'a0, 'a1, 'a2> {
    c: &'a0 BoundCtx,
    var: *const sift_abi::PgNode,
    bounds: &'a1 mut [CSiftAggBound],
    n: &'a2 mut i32,
    has_lo: bool,
    lo: i64,
    has_hi: bool,
    hi: i64,
}
fn bound_add(
    BoundAddArgs {
        c,
        var,
        bounds,
        n,
        has_lo,
        lo,
        has_hi,
        hi,
    }: BoundAddArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    let vp = pg_fields::var_info(var as *const _);
    let varno = (vp & 0xffff) as u32;
    let varattno = ((vp >> 16) & 0xffff) as i16;
    let varlevelsup = ((vp >> 32) & 0xffff) as u32;
    let vartype = native_ast::expr_type(var as *const _)? as u32;
    if varno != c.relid || varlevelsup != 0 || varattno <= 0 || !is_bound_type(vartype) {
        return Ok(());
    }
    let ia = ca::AddVar {
        arg0: c.input,
        arg1: var.cast_mut(),
        ..Default::default()
    }
    .run()?;
    let slot = ia.index0;
    if slot < 0 || ia.index1 != 0 {
        return Ok(());
    }
    let mut tmp = [BoundSlot::default(); SIFT_AGG_MAX_BOUNDS];
    let cur = (*n).clamp(0, SIFT_AGG_MAX_BOUNDS as i32) as usize;
    for i in 0..cur {
        tmp[i] = BoundSlot {
            slot: bounds[i].slot,
            has_lo: bounds[i].has_lo,
            has_hi: bounds[i].has_hi,
            lo: bounds[i].lo,
            hi: bounds[i].hi,
            isnull: bounds[i].isnull,
        };
    }
    let mut new_n = cur;
    agg_bound_merge(&mut tmp, &mut new_n, slot, has_lo, lo, has_hi, hi);
    for i in 0..new_n {
        bounds[i] = CSiftAggBound {
            slot: tmp[i].slot,
            has_lo: tmp[i].has_lo,
            has_hi: tmp[i].has_hi,
            lo: tmp[i].lo,
            hi: tmp[i].hi,
            isnull: tmp[i].isnull,
        };
    }
    *n = new_n as i32;
    Ok(())
}
fn op_name_and_ns(opno: u32) -> Result<(Option<String>, u32), SiftError> {
    let mut a = ca::Column::default();
    a.oid0 = 1;
    a.oid2 = opno;
    a.execute()?;
    let name = if a.arg2.is_null() {
        None
    } else {
        Some(cstr_owned(a.arg2.cast::<c_char>()))
    };
    let opcode = a.oid1;
    let mut b = ca::Column::default();
    b.oid0 = 1;
    b.oid4 = opcode;
    b.execute()?;
    Ok((name, b.oid2))
}
fn bound_of_op(
    c: &BoundCtx,
    op: *const sift_abi::PgNode,
    bounds: &mut [CSiftAggBound],
    n: &mut i32,
) -> Result<(), SiftError> {
    let opno = (pg_fields::operator(op as *const _) & 0xffff_ffff) as u32;
    let args = pg_fields::op_args(op as *const _).cast::<c_void>();
    if pg_list_len(args.cast())? != 2 {
        return Ok(());
    }
    let (Some(name), ns) = op_name_and_ns(opno)? else {
        return Ok(());
    };
    if ns != PG_CATALOG_NAMESPACE {
        return Ok(());
    }
    let cname = cstring_lossy(&name);
    let mut cmp = 0i32;
    if !unsafe { sift_agg_cmp_op_of(cname.as_ptr(), &mut cmp) } {
        return Ok(());
    }
    let l = pg_list_nth(args.cast(), 0)?;
    let r = pg_list_nth(args.cast(), 1)?;
    let ltag = pg_fields::tag(l as *const _);
    let swapped = ltag != 1 && ltag != 11;
    let (lhs, rhs) = if swapped { (r, l) } else { (l, r) };
    let lhstag = pg_fields::tag(lhs as *const _);
    let (var, v) = if lhstag == 1 {
        let vt = native_ast::expr_type(lhs as *const _)? as u32;
        let Some(v) = bound_operand(c, rhs, vt)? else {
            return Ok(());
        };
        (lhs, v)
    } else if lhstag == 11 {
        let cargs = native_ast::coalesce_args(lhs as *const _) as usize as *const sift_abi::PgNode;
        if pg_list_len(cargs.cast())? != 2 {
            return Ok(());
        }
        let a0 = pg_list_nth(cargs.cast(), 0)?;
        if pg_fields::tag(a0 as *const _) != 1 {
            return Ok(());
        }
        let vt = native_ast::expr_type(a0 as *const _)? as u32;
        let Some(v) = bound_operand(c, rhs, vt)? else {
            return Ok(());
        };
        let Some(d) = bound_operand(c, pg_list_nth(cargs.cast(), 1)?, vt)? else {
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
        (a0, v)
    } else {
        return Ok(());
    };
    if let Some((has_lo, lo, has_hi, hi)) = bound_interval_for_cmp(cmp, swapped, v) {
        bound_add(BoundAddArgs {
            c,
            var,
            bounds,
            n,
            has_lo,
            lo,
            has_hi,
            hi,
        })?;
    }
    Ok(())
}
fn scalar_array_ints(
    c: &BoundCtx,
    sa: *const sift_abi::PgNode,
) -> Result<Option<(*mut sift_abi::PgNode, *const i64, usize)>, SiftError> {
    let pk = native_ast::scalar_op(sa as *const _);
    let opno = (pk & 0xffff_ffff) as u32;
    let use_or = (pk >> 32) != 0;
    if !use_or {
        return Ok(None);
    }
    let (Some(name), _) = op_name_and_ns(opno)? else {
        return Ok(None);
    };
    if name != "=" {
        return Ok(None);
    }
    let args = native_ast::scalar_args(sa as *const _) as usize as *const sift_abi::PgNode;
    let var = pg_list_nth(args.cast(), 0)?;
    if pg_fields::tag(var as *const _) != 1 {
        return Ok(None);
    }
    let vt = native_ast::expr_type(var as *const _)? as u32;
    if !is_bound_type(vt) {
        return Ok(None);
    }
    let mut a = ca::Array::default();
    a.arg0 = pg_list_nth(args.cast(), 1)?;
    a.oid1 = vt;
    a.arg1 = c.params;
    a.arg2 = c.input;
    a.execute()?;
    if !a.flag0 {
        return Ok(None);
    }
    Ok(Some((var, a.arg3.cast::<i64>(), a.index0.max(0) as usize)))
}
fn bounds_of_res(
    c: &BoundCtx,
    raw_clause: *const sift_abi::PgNode,
    bounds: &mut [CSiftAggBound],
    n: &mut i32,
) -> Result<(), SiftError> {
    let clause = unwrap_rinfo(raw_clause)?;
    let tag = pg_fields::tag(clause as *const _);
    if tag == 4 {
        bound_of_op(c, clause, bounds, n)?;
    } else if tag == 9 {
        if let Some((var, vals, cnt)) = scalar_array_ints(c, clause)? {
            if cnt > 0 {
                let (lo, hi) = unsafe { (*vals, *vals.add(cnt - 1)) };
                bound_add(BoundAddArgs {
                    c,
                    var,
                    bounds,
                    n,
                    has_lo: true,
                    lo,
                    has_hi: true,
                    hi,
                })?;
            }
        }
    } else if tag == 6 {
        let bop = native_ast::bool_kind(clause as *const _);
        let args = native_ast::bool_args(clause as *const _) as usize as *const sift_abi::PgNode;
        if bop == 2 && pg_list_len(args.cast())? == 1 {
            let de = pg_list_nth(args.cast(), 0)?;
            if pg_fields::tag(de as *const _) == 28 {
                let dargs = pg_fields::op_args(de as *const _).cast::<c_void>();
                let dopno = (pg_fields::operator(de as *const _) & 0xffff_ffff) as u32;
                if pg_list_len(dargs.cast())? == 2 {
                    if let (Some(name), PG_CATALOG_NAMESPACE) = op_name_and_ns(dopno)? {
                        if name == "=" {
                            let l = pg_list_nth(dargs.cast(), 0)?;
                            let r = pg_list_nth(dargs.cast(), 1)?;
                            let sw = pg_fields::tag(l as *const _) != 1;
                            let (var, other) = if sw { (r, l) } else { (l, r) };
                            if pg_fields::tag(var as *const _) == 1 {
                                let vt = native_ast::expr_type(var as *const _)? as u32;
                                if let Some(v) = bound_operand(c, other, vt)? {
                                    bound_add(BoundAddArgs {
                                        c,
                                        var,
                                        bounds,
                                        n,
                                        has_lo: true,
                                        lo: v,
                                        has_hi: true,
                                        hi: v,
                                    })?;
                                }
                            }
                        }
                    }
                }
            }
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
            let c = BoundCtx {
                relid,
                params: params.cast(),
                input: input.cast(),
            };
            let bslice = slice::from_raw_parts_mut(bound, SIFT_AGG_MAX_BOUNDS);
            let nref = &mut *n;
            bounds_of_res(&c, clause.cast(), bslice, nref)
        });
    }
}
fn range_add(out: &mut CSiftAggRangeSet, r: &CSiftAggRange) -> bool {
    if r.nbounds == 0 || out.nranges >= SIFT_AGG_MAX_RANGES as i32 {
        return false;
    }
    let nb = (r.nbounds as usize).min(SIFT_AGG_MAX_BOUNDS);
    let mut tmp = [BoundSlot::default(); SIFT_AGG_MAX_BOUNDS];
    for i in 0..nb {
        tmp[i] = BoundSlot {
            slot: r.bound[i].slot,
            has_lo: r.bound[i].has_lo,
            has_hi: r.bound[i].has_hi,
            lo: r.bound[i].lo,
            hi: r.bound[i].hi,
            isnull: r.bound[i].isnull,
        };
    }
    if !agg_range_is_empty(&tmp[..nb]) {
        unsafe { *out.range.add(out.nranges as usize) = *r };
        out.nranges += 1;
    }
    true
}
fn zero_range() -> CSiftAggRange {
    CSiftAggRange {
        nbounds: 0,
        bound: [CSiftAggBound {
            slot: 0,
            has_lo: false,
            has_hi: false,
            lo: 0,
            hi: 0,
            isnull: false,
        }; SIFT_AGG_MAX_BOUNDS],
    }
}
fn ranges_of(
    c: &BoundCtx,
    raw_d: *const sift_abi::PgNode,
    out: &mut CSiftAggRangeSet,
) -> Result<bool, SiftError> {
    unsafe {
        let d = unwrap_rinfo(raw_d)?;
        let tag = pg_fields::tag(d as *const _);
        if tag == 6 && native_ast::bool_kind(d as *const _) == 1 {
            let args = native_ast::bool_args(d as *const _) as usize as *const sift_abi::PgNode;
            for i in 0..pg_list_len(args.cast())? {
                if !ranges_of(c, pg_list_nth(args.cast(), i)?, out)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        if tag == 9 {
            let Some((var, vals, cnt)) = scalar_array_ints(c, d)? else {
                return Ok(false);
            };
            if (out.nranges as usize) + cnt > SIFT_AGG_MAX_RANGES {
                let mut r = zero_range();
                if cnt > 0 {
                    let (lo, hi) = (*vals, *vals.add(cnt - 1));
                    bound_add(BoundAddArgs {
                        c,
                        var,
                        bounds: &mut r.bound,
                        n: &mut r.nbounds,
                        has_lo: true,
                        lo,
                        has_hi: true,
                        hi,
                    })?;
                }
                return Ok(range_add(out, &r));
            }
            for i in 0..cnt {
                let mut r = zero_range();
                let v = *vals.add(i);
                bound_add(BoundAddArgs {
                    c,
                    var,
                    bounds: &mut r.bound,
                    n: &mut r.nbounds,
                    has_lo: true,
                    lo: v,
                    has_hi: true,
                    hi: v,
                })?;
                if !range_add(out, &r) {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        let mut r = zero_range();
        let is_and = tag == 6 && native_ast::bool_kind(d as *const _) == 0;
        let mut items = Vec::new();
        if is_and {
            let args = native_ast::bool_args(d as *const _) as usize as *const sift_abi::PgNode;
            for i in 0..pg_list_len(args.cast())? {
                items.push(pg_list_nth(args.cast(), i)? as *const sift_abi::PgNode);
            }
        } else {
            items.push(d);
        }
        for arg in items {
            if pg_fields::tag(arg as *const _) == 7 {
                let nt = native_ast::null_test(arg as *const _);
                let nt_type = nt & 0xff;
                let argisrow = (nt >> 8) != 0;
                let inner =
                    native_ast::null_arg(arg as *const _) as usize as *const sift_abi::PgNode;
                if nt_type == 0 && !argisrow && pg_fields::tag(inner as *const _) == 1 {
                    bound_add(BoundAddArgs {
                        c,
                        var: inner,
                        bounds: &mut r.bound,
                        n: &mut r.nbounds,
                        has_lo: false,
                        lo: 0,
                        has_hi: false,
                        hi: 0,
                    })?;
                    continue;
                }
            }
            bounds_of_res(c, arg, &mut r.bound, &mut r.nbounds)?;
        }
        Ok(range_add(out, &r))
    }
}
fn range_set_of(
    keep: *mut sift_abi::PgNode,
    raw_clause: *const sift_abi::PgNode,
    null_test: bool,
    relid: u32,
    params: *mut sift_abi::PgNode,
    input: *mut sift_abi::PgNode,
    out: &mut CSiftAggRangeSet,
) -> Result<bool, SiftError> {
    let clause = unwrap_rinfo(raw_clause)?;
    let tag = pg_fields::tag(clause as *const _);
    let ok = if null_test {
        tag == 7
    } else {
        tag == 6 && native_ast::bool_kind(clause as *const _) == 1
    };
    if !ok {
        return Ok(false);
    }
    let arr = pg_alloc_cx(
        keep.cast(),
        SIFT_AGG_MAX_RANGES * size_of::<CSiftAggRange>(),
        align_of::<CSiftAggRange>(),
        false,
    )?
    .cast::<CSiftAggRange>();
    *out = CSiftAggRangeSet {
        nranges: 0,
        range: arr,
        periodic: false,
    };
    let c = BoundCtx {
        relid,
        params,
        input,
    };
    ranges_of(&c, clause, out)
}
pub unsafe extern "C" fn sift_agg_or_ranges_of(
    keep: *mut c_void,
    clause: *const c_void,
    relid: u32,
    params: *mut c_void,
    input: *mut c_void,
    out: *mut CSiftAggRangeSet,
) -> bool {
    rs_out(|| {
        range_set_of(
            keep.cast(),
            clause.cast(),
            false,
            relid,
            params.cast(),
            input.cast(),
            unsafe { &mut *out },
        )
    })
}
pub unsafe extern "C" fn sift_agg_null_range_of(
    keep: *mut c_void,
    clause: *const c_void,
    relid: u32,
    params: *mut c_void,
    input: *mut c_void,
    out: *mut CSiftAggRangeSet,
) -> bool {
    rs_out(|| {
        range_set_of(
            keep.cast(),
            clause.cast(),
            true,
            relid,
            params.cast(),
            input.cast(),
            unsafe { &mut *out },
        )
    })
}
pub unsafe extern "C" fn sift_agg_ranges_of(
    keep: *mut c_void,
    clause: *const c_void,
    relid: u32,
    params: *mut c_void,
    input: *mut c_void,
    out: *mut CSiftAggRangeSet,
) -> bool {
    rs_out(|| {
        let cl = unwrap_rinfo(clause.cast())?;
        if range_set_of(
            keep.cast(),
            cl,
            false,
            relid,
            params.cast(),
            input.cast(),
            unsafe { &mut *out },
        )? {
            return Ok(true);
        }
        let mut a = ca::Ranges::default();
        a.arg0 = keep.cast();
        a.arg1 = cl.cast_mut();
        a.oid1 = relid;
        a.arg2 = params.cast();
        a.arg3 = input.cast();
        a.arg4 = out.cast();
        a.execute()?;
        Ok(a.flag0)
    })
}
