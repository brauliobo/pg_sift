//! Full Rust implementation of `src/agg/expr/{pg,num}.h`, replacing
//! `agg_plan_expr_eval.c` (676 LOC) and `agg_plan_expr_num.c` (387 LOC).

use crate::hooks::pg_fields;
use crate::plan::cte::tree;
use crate::plan::join::pg::{u64_p, u64_pm};
use crate::plan::s1::ast;
use crate::plan::s1::exec::executor;
use core::ffi::c_void;
use core::ffi::{CStr, c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_pg_base::host_result;
use sift_pg_base::pg::ast::{list_iter_int, list_iter_ptr};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::crt::host_cb as native_ast;

use sift_abi::pg::{
    BPCHAROID, DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
    VARCHAROID,
};
use sift_agg_vexpr::VAL_CACHE_INIT_CAP;
use sift_host::SiftError;

use crate::hooks::pg_node_list;
use crate::hooks::{
    expr_bind_aggregate, expr_case_aggregate, expr_filter_to_case, expr_null_aggregate,
    expr_num_derive,
};
use crate::hooks::{
    expr_cache_ok, expr_case_count_pred, expr_collect_vars, expr_executable, expr_leader_only,
    expr_plan_coalesce, expr_plan_ok, expr_strip_zero_interval,
};
use crate::hooks::{expr_derive, expr_derive_row, expr_evaluate};
use sift_abi::agg::{SVEC_DATUM, SVEC_I64, SVEC_STRVIEW};
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec};
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftAggDerive, CSiftVxOut};
use sift_pg_agg_abi::crt_expr_eval::{CSiftAggPgExpr, MAX_COLS};
use sift_pg_agg_abi::f2_agg_two_core::CSiftAggPgIn;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};

use crate::plan::expr::coalesce::{
    SiftRsPgexprDeriveEndArgs, sift_rs_has_float_sum_avg_native, sift_rs_pgexpr_derive_end,
    sift_rs_val_cache_init_fields,
};
use crate::plan::expr::numeric::sift_rs_vn_derive;
use sift_pg_agg_abi::expr_coalesce::{CSiftValCache, CSiftValSlot};

use crate::abi::consts::SVD_PG_EXPR;
use crate::plan::consts::{SIFT_AGG_PGX_INTS, SVD_NUM_EXPR};
use sift_pg_agg_exec::consts::{SVD_CASE_STR, SVD_URL_HOST};

use crate::plan::consts::{TAG_AGGREF, TAG_CONST, TAG_LIST, TAG_VAR};

use crate::plan::consts::{
    F_AVG_FLOAT4, F_AVG_FLOAT8, F_SUM_FLOAT4_OID as F_SUM_FLOAT4, F_SUM_FLOAT8_OID as F_SUM_FLOAT8,
};

const WHY_CONST_GROUP: &CStr =
    c"its group keys read no column: the one group is a row of the process that read some";
const WHY_GENERIC_DIST: &CStr = c"a group key of a type the scan does not group by its bytes is held by codes of the process that read it";
const WHY_EXPR_UNSAFE: &CStr =
    c"an expression it computes reads a value the leader sets or runs a function that is not parallel safe";
const WHY_COND_UNSAFE: &CStr =
    c"a condition it tests reads a value the leader sets or runs a function that is not parallel safe";
const WHY_LIMIT_UNSAFE: &CStr =
    c"its LIMIT or OFFSET reads a value the leader sets or runs a function that is not parallel safe";

pub use sift_pg_agg_exec::shared::f2::preagg::CSiftAggPgItem;

fn leader_only(root: u64, node: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    expr_leader_only(root, node.expose_provenance() as u64)
}

pub fn pgexpr_resolve(x: &mut CSiftAggPgExpr) -> Result<u32, SiftError> {
    let info = ast::type_native(u64::from(x.restype))?;
    if x.res_of != x.restype {
        x.res_of = x.restype;
        x.res_native = info.0 != 0;
        x.res_typlen = 0;
        x.res_typbyval = false;
        if !x.res_native {
            let tb = ast::type_layout(u64::from(x.restype))?;
            x.res_typlen = (tb & 0xffff) as u16 as i16;
            x.res_typbyval = ((tb >> 16) & 1) != 0;
        }
    }
    Ok(if x.res_native {
        info.1 as u32
    } else {
        SVEC_DATUM
    })
}

fn pgexpr_item_at(s: &CSiftAggSpec, at: c_int, out: &mut CSiftAggPgItem) -> Result<(), SiftError> {
    let item = pg_fields::nth(s.pgexpr as *const _, i64::from(at)).cast::<PgList>();
    out.expr = pg_fields::nth(item.cast_const(), 0).cast();
    let ints = pg_fields::nth(item.cast_const(), 1).cast::<PgList>();
    let mut it = unsafe { list_iter_int(ints.cast()) };
    out.restype = it.next().unwrap_or(0) as u32;
    let nin = it.len() / (SIFT_AGG_PGX_INTS as usize);
    out.nin = nin as c_int;
    for slot in &mut out.col[..nin] {
        *slot = CSiftAggCol {
            attno: it.next().unwrap_or(0) as c_int,
            typid: it.next().unwrap_or(0) as u32,
            scale: it.next().unwrap_or(0) as c_int,
            src: it.next().unwrap_or(0) as u32,
            slot: it.next().unwrap_or(0) as c_int,
            ..CSiftAggCol::default()
        };
    }
    Ok(())
}

fn pgexpr_vec_type(s: &CSiftAggSpec, d: &CSiftAggDerive) -> Result<u32, SiftError> {
    let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
    pgexpr_item_at(s, d.aux as c_int, &mut it)?;
    let info = ast::type_native(u64::from(it.restype))?;
    Ok(if info.0 != 0 {
        info.1 as u32
    } else {
        SVEC_DATUM
    })
}

fn pgexpr_sourceless(s: &CSiftAggSpec, d: &CSiftAggDerive) -> Result<bool, SiftError> {
    if d.kind != SVD_PG_EXPR {
        return Ok(false);
    }
    let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
    pgexpr_item_at(s, d.aux as c_int, &mut it)?;
    Ok(it.nin == 0)
}

pub fn pgexpr_reset_cache(x: *mut CSiftAggPgExpr) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if x.is_null() {
            return Ok(());
        }
        let vc = (*x).val_cache;
        if vc.is_null() {
            return Ok(());
        }
        let (ccx, is_text) = (((*vc).cache_cx).cast::<c_void>(), (*vc).is_text);
        let _ = crate::plan::host::pg::reset_context(ccx.cast())?;
        let slots_bytes = (VAL_CACHE_INIT_CAP * size_of::<CSiftValSlot>()) as u64;
        let slots =
            crate::plan::host::pg::context_zero(ccx.cast(), slots_bytes)?.cast::<CSiftValSlot>();
        sift_rs_val_cache_init_fields(&mut *vc, slots, is_text);
        Ok(())
    }
}

fn pgexpr_open_pg(
    cx: *mut sift_abi::PgNode,
    ps: *mut sift_abi::PgNode,
    e: *mut PgNode,
    xr: &mut CSiftAggPgExpr,
) -> Result<(), SiftError> {
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()) };
    let n = xr.nin.max(1) as u64;
    let desc = crate::plan::host::pg::template_desc((n) as i64)?;
    if xr.nin == 0 {
        let _ = executor::init_attribute(desc, 1, ptr::null_mut(), u64::from(INT4OID), -1)?;
    } else {
        for i in 0..(xr.nin as usize) {
            let _ = executor::init_attribute(
                desc,
                (i + 1) as u64,
                ptr::null_mut(),
                u64::from(xr.inputs[i].typid),
                -1,
            )?;
        }
    }
    let _ = executor::finish_tuple_desc(desc)?;
    let slot = crate::plan::host::pg::single_slot(desc, 0)?;
    let ec = executor::expression_context(ps)?.cast::<sift_abi::PgExprContext>();
    let _ = executor::set_scan_tuple(ec.cast(), slot);
    let state = crate::plan::host::pg::init_expr(e.cast(), ps)?;
    let ety = native_ast::expr_type(e.cast_const())?;
    let tb = ast::type_layout(ety)?;
    xr.slot = slot.cast();
    xr.econtext = ec;
    xr.state = state.cast();
    xr.eval_typlen = (tb & 0xffff) as u16 as i16;
    xr.eval_byval = ((tb >> 16) & 1) != 0;
    if !xr.eval_byval {
        let rcx = crate::plan::host::pg::create_context(
            cx,
            c"sift expression results".as_ptr().cast_mut().cast(),
        )?
        .cast::<sift_abi::HostMemCtx>();
        xr.result_cx = rcx;
    }
    Ok(())
}

pub fn pgexpr_open(
    cx: *mut sift_abi::PgNode,
    ps: *mut sift_abi::PgNode,
    e: *mut PgNode,
    nin: c_int,
    pin: *const CSiftAggPgIn,
) -> Result<*mut CSiftAggPgExpr, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let xp = crate::plan::host::pg::context_zero(cx, size_of::<CSiftAggPgExpr>() as u64)?;
        let x = xp.cast::<CSiftAggPgExpr>();
        let xr = &mut *x;
        xr.cx = cx.cast();
        xr.nin = nin;
        let n = (nin.max(0) as usize).min(MAX_COLS);
        for i in 0..n {
            let mut p = *pin.add(i);
            p.typid = native_ast::base_type(u32::from(p.typid))? as u32;
            xr.inputs[i] = p;
        }
        let _ = pgexpr_open_pg(cx, ps, e, xr)?;
        expr_plan_coalesce(e.expose_provenance() as u64, xr)?;
        if nin == 1 && matches!(xr.inputs[0].typid, TIMESTAMPOID | TIMESTAMPTZOID) {
            let _ = executor::open_step(cx, e.cast(), (&raw mut xr.step).cast())?;
        } else if nin == 1
            && !xr.coal.active
            && !(native_ast::volatile(e.cast_const())? != 0)
            && matches!(
                xr.inputs[0].typid,
                DATEOID | INT2OID | INT4OID | INT8OID | TEXTOID | VARCHAROID | BPCHAROID
            )
            && expr_cache_ok(u64_pm(ps), e.expose_provenance() as u64)?
        {
            let vc_ptr =
                crate::plan::host::pg::context_zero(cx, size_of::<CSiftValCache>() as u64)?
                    .cast::<CSiftValCache>();
            let ccx = crate::plan::host::pg::create_context(
                cx,
                c"sift expr cache".as_ptr().cast_mut().cast(),
            )?
            .cast::<sift_abi::HostMemCtx>();
            let slots_bytes = (VAL_CACHE_INIT_CAP * size_of::<CSiftValSlot>()) as u64;
            let slots = crate::plan::host::pg::context_zero(ccx.cast(), slots_bytes)?
                .cast::<CSiftValSlot>();
            let is_text = matches!(xr.inputs[0].typid, TEXTOID | VARCHAROID | BPCHAROID);

            (*vc_ptr).cache_cx = ccx;
            sift_rs_val_cache_init_fields(&mut *vc_ptr, slots, is_text);

            xr.val_cache = vc_ptr;
        }
        Ok(x)
    }
}

pub fn pgexpr_of(
    cx: *mut sift_abi::PgNode,
    s: &CSiftAggSpec,
    d: &CSiftAggDerive,
    it: &CSiftAggPgItem,
    pin: *const CSiftAggPgIn,
) -> Result<*mut CSiftAggPgExpr, SiftError> {
    if !s.exec.is_null() {
        let cached = executor::aggregate_item(s.exec.cast(), (d.aux) as u64);
        if cached != 0 {
            return Ok(cached as usize as *mut CSiftAggPgExpr);
        }
    }
    let xp = pgexpr_open(cx, ptr::null_mut(), (it.expr).cast(), it.nin, pin)?;
    // SAFETY: `xp` is a valid `CSiftAggPgExpr`.
    unsafe { (*xp).restype = it.restype };
    Ok(xp)
}

fn ext_exprs(x: &CSiftAggExt) -> Result<u64, SiftError> {
    let mut nodes: Vec<u64> = Vec::with_capacity(16 + (x.ndims.max(0) as usize));
    for p in [
        x.kexpr,
        x.jexpr,
        x.resid,
        x.r#where,
        x.heap_where,
        x.test_quals,
        x.elem_array,
        x.stream_arrays,
        x.late_probe,
        x.late_where,
        x.first_quals,
    ] {
        nodes.push((p) as usize as u64);
    }
    let ew = (x.elem_where).cast::<PgList>();
    for step in unsafe { list_iter_ptr::<PgNode>(ew.cast()) } {
        let item = if pg_fields::tag(step.cast()) == TAG_LIST {
            pg_fields::nth(step.cast(), 0)
        } else {
            step
        };
        nodes.push((item) as usize as u64);
    }
    for d in 0..(x.ndims.max(0) as usize).min(x.on.len()) {
        nodes.push((x.on[d]) as usize as u64);
    }
    pg_node_list(&nodes, false)
}

pub fn spec_expr_serial_why(
    root: *mut sift_abi::PgNode,
    s: &CSiftAggSpec,
) -> Result<*const c_char, SiftError> {
    let root_u = u64_pm(root);
    let pgl = (s.pgexpr).cast::<PgList>();
    for item in unsafe { list_iter_ptr::<PgList>(pgl.cast()) } {
        if leader_only(root_u, pg_fields::nth(item.cast_const(), 0))? {
            return Ok(WHY_EXPR_UNSAFE.as_ptr());
        }
    }
    let mut route = s.route;
    while !route.is_null() {
        let out = ast::aggscoperoute_next_fields(route.cast())?;
        if leader_only(root_u, out.1)? {
            return Ok(WHY_COND_UNSAFE.as_ptr());
        }
        route = out.0.cast();
    }
    if leader_only(root_u, s.vqual.cast())?
        || leader_only(root_u, s.filter.cast())?
        || leader_only(root_u, s.prune_array.cast())?
    {
        return Ok(WHY_COND_UNSAFE.as_ptr());
    }
    if !s.ext.is_null() {
        // SAFETY: `s.ext` is valid when non-null.
        let ext = unsafe { &*s.ext };
        if !ext.test_inits.is_null()
            || leader_only(root_u, ext_exprs(ext)? as usize as *mut sift_abi::PgNode)?
        {
            return Ok(WHY_COND_UNSAFE.as_ptr());
        }
    }
    let ps_io = ast::parallel_safe(root, s.indexqual.cast())?;
    if ps_io == 0 {
        return Ok(WHY_COND_UNSAFE.as_ptr());
    }
    if leader_only(root_u, s.topk_count.cast())? || leader_only(root_u, s.skip.cast())? {
        return Ok(WHY_LIMIT_UNSAFE.as_ptr());
    }
    Ok(ptr::null())
}

fn aggref_is_plain_var_or_star(a: *mut PgNode) -> Result<bool, SiftError> {
    if a.is_null() {
        return Ok(true);
    }
    if !pg_fields::agg_filter(a.cast_const()).is_null() {
        return Ok(false);
    }
    let args = pg_fields::agg_args(a.cast_const()).cast::<PgList>();
    if args.is_null() {
        return Ok(true);
    }
    if pg_fields::length(args.cast_const()) == 1 {
        let te = pg_fields::nth(args.cast_const(), 0).cast::<PgNode>();
        let expr = pg_fields::target_expr(te.cast_const());
        return Ok(pg_fields::tag(expr.cast_const()) == TAG_VAR);
    }
    Ok(false)
}

struct RenumCtx {
    relid: u32,
    elem_relid: u32,
    vars: *mut PgList,
}

pub fn pgexpr_renumber(
    e: *mut sift_abi::PgNode,
    relid: u64,
    elem_relid: u64,
    vars: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    if e.is_null() {
        return Ok(0);
    }
    let ctx = RenumCtx {
        relid: relid as u32,
        elem_relid: elem_relid as u32,
        vars: vars.cast(),
    };
    renum_step(e, &ctx)
}

fn renum_step(n: *mut sift_abi::PgNode, ctx: &RenumCtx) -> Result<u64, SiftError> {
    tree::mutate_expr(n, &mut |x| {
        if pg_fields::tag(x as *const _) == TAG_VAR {
            let vp = pg_fields::var_info(x as *const _);
            let vno = (vp & 0xffff) as u32;
            let vatt = ((vp >> 16) & 0xffff) as i16;
            if vno == ctx.relid || (ctx.elem_relid != 0 && vno == ctx.elem_relid) {
                for (k, w) in unsafe { list_iter_ptr::<PgNode>(ctx.vars.cast()) }.enumerate() {
                    let wp = pg_fields::var_info(w.cast_const());
                    if (wp & 0xffff) as u32 == vno && ((wp >> 16) & 0xffff) as i16 == vatt {
                        return Ok(Some(
                            (ast::copy(x as usize as *mut sift_abi::PgNode, k as i64 + 1)?) as usize
                                as u64,
                        ));
                    }
                }
                return Err(SiftError::invalid(
                    "a column of an expression of the aggregate scan is not among its inputs",
                ));
            }
        }
        Ok(None)
    })
}

fn num_mut_step(
    n: *mut sift_abi::PgNode,
    rewrite: fn(u64) -> Result<u64, SiftError>,
) -> Result<u64, SiftError> {
    tree::mutate_expr(n, &mut |x| {
        if pg_fields::tag(x as *const _) == TAG_AGGREF {
            let r = if aggref_is_plain_var_or_star(x as usize as *mut PgNode)? {
                native_ast::copy(x as *const _)?
            } else {
                rewrite(x)?
            };
            if r != 0 {
                return Ok(Some(r));
            }
        }
        Ok(None)
    })
}

fn vn_rewrite_aggs(expr: *mut PgNode, rewrite: bool) -> Result<*mut sift_abi::PgNode, SiftError> {
    if !rewrite || expr.is_null() {
        return Ok(expr.cast());
    }
    let tag = pg_fields::tag(expr.cast_const());
    if tag == TAG_VAR
        || tag == TAG_CONST
        || (tag == TAG_AGGREF && aggref_is_plain_var_or_star(expr)?)
    {
        return Ok(expr.cast());
    }
    let m3 = num_mut_step(expr.cast(), expr_case_aggregate)? as usize as *mut sift_abi::PgNode;
    let m4 = num_mut_step(m3, expr_null_aggregate)? as usize as *mut sift_abi::PgNode;
    Ok(ast::collapse_offset_sums(m4)?)
}

pub fn pgexpr_item_at_pub(
    s: *const CSiftAggSpec,
    at: c_int,
    out: *mut CSiftAggPgItem,
) -> Result<(), SiftError> {
    unsafe { pgexpr_item_at(&*s, at, &mut *out) }
}
pub fn pgexpr_vec_type_pub(
    s: *const CSiftAggSpec,
    d: *const CSiftAggDerive,
) -> Result<u32, SiftError> {
    unsafe { pgexpr_vec_type(&*s, &*d) }
}
pub fn pgexpr_sourceless_pub(
    s: *const CSiftAggSpec,
    d: *const CSiftAggDerive,
) -> Result<bool, SiftError> {
    unsafe { pgexpr_sourceless(&*s, &*d) }
}
pub fn derive_vec_type(s: *const CSiftAggSpec, d: *const CSiftAggDerive) -> Result<u32, SiftError> {
    let (spec, derive) = unsafe { (&*s, &*d) };
    Ok(match derive.kind {
        SVD_PG_EXPR => pgexpr_vec_type(spec, derive)?,
        SVD_URL_HOST | SVD_CASE_STR => SVEC_STRVIEW,
        _ => SVEC_I64,
    })
}
pub fn case_count_pred(
    e: *const PgNode,
    sum: bool,
) -> Result<(*const PgNode, *const PgNode), SiftError> {
    let (pred, res) = expr_case_count_pred(u64_p(e), sum)?.unwrap_or_default();
    Ok((
        pred as usize as *const PgNode,
        res as usize as *const PgNode,
    ))
}
pub fn pgexpr_vars(
    e: *const PgNode,
    relid: u32,
    elem_relid: u32,
) -> Result<(bool, *mut PgList), SiftError> {
    let (vars, ok) = expr_collect_vars(u64_p(e), relid, elem_relid)?;
    Ok((ok, vars as usize as *mut PgList))
}
#[allow(clippy::too_many_arguments)]
pub fn pgexpr_derive_of(
    root: *mut sift_abi::HostPlannerInfo,
    rs: *const PgNode,
    relid: u32,
    e: *mut PgNode,
    needs_col: bool,
    d_ptr: *mut CSiftAggDerive,
    restype_out: *mut u32,
    items_ptr: *mut *mut PgNode,
) -> Result<bool, SiftError> {
    unsafe {
        let elem_relid = ast::aggresolver_elem_relid(rs.cast_mut())?;
        if pg_fields::tag(e.cast_const()) == TAG_VAR
            || !expr_plan_ok(u64_pm(root), e.expose_provenance() as u64, false)?
        {
            return Ok(false);
        }
        let (vars, vok) =
            expr_collect_vars(e.expose_provenance() as u64, relid, elem_relid as u32)?;
        if !vok || (vars == 0 && needs_col) {
            return Ok(false);
        }
        let rt = native_ast::base_type((native_ast::expr_type(e.cast_const())?) as u32)? as u32;
        let mut ints = ast::int_list(u64::from(rt))?;
        let d = &mut *d_ptr;
        for (i, v) in list_iter_ptr::<PgNode>(vars as *const _).enumerate() {
            let mut col = CSiftAggCol::default();
            let res = ast::ast_u2p(rs.cast_mut(), v, (&raw mut col).cast())?;
            if res.0 == 0 {
                return Ok(false);
            }
            if i == 0 {
                d.src = col;
            }
            ints = ast::append_int(
                ints,
                res.1,
                u64::from(col.typid),
                col.scale as u32 as u64,
                u64::from(col.src),
                col.slot as u32 as u64,
            )?;
        }
        let renum = pgexpr_renumber(
            e,
            u64::from(relid),
            elem_relid,
            vars as usize as *mut sift_abi::PgNode,
        )?;
        let item = ast::list2(renum, ints)?.cast::<PgNode>();
        let items = *items_ptr.cast::<*mut sift_abi::PgList>();
        let iter = sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(items.cast());
        let nitems = iter.len() as i64;
        let mut at = nitems;
        for (idx, seen) in iter.enumerate() {
            if native_ast::equal(seen.cast_const(), item.cast_const())? != 0 {
                at = idx as i64;
                break;
            }
        }
        if at == nitems {
            let new_items = ast::append(items.cast(), item.cast())?;
            core::ptr::write_unaligned(items_ptr, new_items);
        }
        d.kind = SVD_PG_EXPR;
        d.aux = at;
        if !restype_out.is_null() {
            *restype_out = rt;
        }
        Ok(true)
    }
}
pub fn spec_pg_inputs(s: *const CSiftAggSpec) -> Result<c_int, SiftError> {
    unsafe {
        let s = &*s;
        let mut n = 0i32;
        for k in 0..(s.nderive.max(0) as usize) {
            if s.derive[k].kind == SVD_PG_EXPR {
                let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
                pgexpr_item_at(s, s.derive[k].aux as c_int, &mut it)?;
                n += it.nin;
            }
        }
        Ok(n)
    }
}
pub fn spec_serial_why(
    root: *mut sift_abi::HostPlannerInfo,
    s_ptr: *const CSiftAggSpec,
) -> Result<*const c_char, SiftError> {
    unsafe {
        let s = &*s_ptr;
        if s.constant_groups {
            return Ok(WHY_CONST_GROUP.as_ptr());
        }
        let mut distinct = false;
        for j in 0..(s.naggs.max(0) as usize) {
            let kind = (*s.agg.add(j)).kind;
            if ast::kind_distinct(u64::from(kind))? != 0 {
                distinct = true;
                break;
            }
        }
        if distinct {
            for i in 0..(s.nkeys.max(0) as usize) {
                if ast::key_generic(s_ptr.cast_mut().cast(), s.key.add(i).cast())? != 0 {
                    return Ok(WHY_GENERIC_DIST.as_ptr());
                }
            }
        }
        spec_expr_serial_why(root.cast(), s)
    }
}
pub fn pgexpr_eval_one(
    x: *mut CSiftAggPgExpr,
    inp: *const *const CSiftVec,
    row: u16,
) -> Result<(), SiftError> {
    unsafe {
        let result_cx = ((*x).result_cx) as usize as u64;
        let (res, isnull) = crate::hooks::eval_one_row_pub(
            &mut *x,
            inp,
            row,
            result_cx,
            false,
        )?;
        (*x).vals[usize::from(row)] = res as usize;
        (*x).isnull[usize::from(row)] = isnull;
    }
    Ok(())
}
unsafe fn derived_vector_type(x: *const CSiftAggPgExpr) -> Result<u32, SiftError> {
    let (native, restype) = unsafe { ((*x).res_native, (*x).restype) };
    Ok(if native {
        ast::type_native(u64::from(restype))?.1 as u32
    } else {
        SVEC_DATUM
    })
}
pub fn pgexpr_evaluate(
    x: *mut CSiftAggPgExpr,
    inp: *const *const CSiftVec,
    bs: *const CSiftBatchSel,
) -> Result<(), SiftError> {
    unsafe { expr_evaluate(x, inp, bs, derived_vector_type(x)?) }
}
pub fn pgexpr_derive(
    x: *mut CSiftAggPgExpr,
    inp: *const *const CSiftVec,
    bs: *const CSiftBatchSel,
    out: *mut CSiftVxOut,
) -> Result<(), SiftError> {
    unsafe { expr_derive(x, inp, bs, out, derived_vector_type(x)?) }
}
pub fn pgexpr_derive_row(
    x: *mut CSiftAggPgExpr,
    inp: *const *const CSiftVec,
    row: u16,
    out: *mut CSiftVxOut,
    all_valid: *mut bool,
) -> Result<(), SiftError> {
    unsafe { expr_derive_row(x, inp, row, out, &mut *all_valid, derived_vector_type(x)?) }
}
pub fn pgexpr_derive_end(
    x: *const CSiftAggPgExpr,
    bs: *const CSiftBatchSel,
    all_valid: bool,
    out: *mut CSiftVxOut,
) -> Result<(), SiftError> {
    unsafe {
        let x = &*x;
        let rvt = derived_vector_type(x)?;
        sift_rs_pgexpr_derive_end(SiftRsPgexprDeriveEndArgs {
            native: x.res_native,
            restype: x.restype,
            res_vec_type: rvt,
            res_typlen: x.res_typlen,
            res_typbyval: x.res_typbyval,
            bs,
            all_valid,
            out,
        });
    }
    Ok(())
}
pub fn pgexpr_derive_begin(x: *mut CSiftAggPgExpr, out: *mut CSiftVxOut) -> Result<(), SiftError> {
    unsafe {
        let _ = crate::plan::host::pg::ast_check_stack()?;
        let (x, out) = (&mut *x, &mut *out);
        let _ = pgexpr_resolve(x)?;
        if !x.result_cx.is_null() {
            let _ = crate::plan::host::pg::reset_context((x.result_cx).cast())?;
        }
        out.valid.fill(0);
    }
    Ok(())
}
pub fn pgexpr_bind(
    cx: *mut PgNode,
    s: *const CSiftAggSpec,
    d: *const CSiftAggDerive,
    col_fn: *const PgNode,
    arg: *mut PgNode,
    in_out: *mut *const CSiftVec,
) -> Result<*mut CSiftAggPgExpr, SiftError> {
    unsafe {
        let (s, d) = (&*s, &*d);
        let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
        pgexpr_item_at(s, d.aux as c_int, &mut it)?;
        let mut pin = [CSiftAggPgIn { typid: 0, scale: 0 }; MAX_COLS];
        for i in 0..(it.nin.max(0) as usize) {
            let c = &it.col[i];
            let vec_ptr = executor::bind_input_column(
                col_fn.cast_mut(),
                arg,
                c.attno as u32 as u64,
                u64::from(c.typid),
                i64::from(c.scale),
            )?;
            *in_out.add(i) = vec_ptr.cast();
            pin[i] = CSiftAggPgIn {
                typid: c.typid,
                scale: c.scale,
            };
        }
        pgexpr_of(cx, s, d, &it, pin.as_ptr())
    }
}
pub fn has_float_sum_avg(s_ptr: *const CSiftAggSpec) -> Result<bool, SiftError> {
    unsafe {
        if sift_rs_has_float_sum_avg_native(s_ptr.cast()) {
            return Ok(true);
        }
        let s = &*s_ptr;
        let list = if !s.gen_written.is_null() {
            (s.gen_written).cast::<PgList>()
        } else {
            (s.genref).cast::<PgList>()
        };
        for a in list_iter_ptr::<PgNode>(list.cast()) {
            let fnoid = pg_fields::agg_info(a.cast_const()) as u32;
            if matches!(
                fnoid,
                F_SUM_FLOAT4 | F_SUM_FLOAT8 | F_AVG_FLOAT4 | F_AVG_FLOAT8
            ) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
pub fn sift_vn_derive_of_rs(
    rs: *const PgNode,
    e: *const PgNode,
    d: *mut CSiftAggDerive,
) -> Result<bool, SiftError> {
    unsafe {
        let max_fac = ast::store_settings()? as usize;
        let Some((facs, cols, scale)) = expr_num_derive(u64_p(rs), u64_p(e), max_fac)? else {
            return Ok(false);
        };
        let d = &mut *d;
        let n = facs.len();
        for (i, f) in facs.iter().enumerate() {
            d.cond[i] = cols[f.col_idx];
            d.cval[i] = f.k;
            d.else_bytes[4 * i] = u8::from(f.neg);
            d.else_bytes[4 * i + 1] = f.p as u8;
            d.else_bytes[4 * i + 2] = f.s as u8;
            d.else_bytes[4 * i + 3] = f.col_scale as u8;
        }
        d.kind = SVD_NUM_EXPR;
        d.ncond = n as c_int;
        d.else_len = (4 * n) as i32;
        d.aux = i64::from(scale);
        d.src = cols[facs[0].col_idx];
        Ok(true)
    }
}
pub fn sift_vn_derive_rs(
    d: *const CSiftAggDerive,
    cond: *const *mut CSiftVec,
    prefix: *const CSiftVec,
    nprefix: c_int,
    bs: *const CSiftBatchSel,
    o: *mut CSiftVxOut,
) -> Result<(), SiftError> {
    unsafe { host_result!(sift_rs_vn_derive(d, cond, prefix, nprefix, bs, o)) }
}
pub fn sift_vn_filter_to_case_rs(a: *const PgNode) -> Result<*mut PgNode, SiftError> {
    if a.is_null() || pg_fields::agg_filter(a).is_null() {
        Ok(ptr::null_mut())
    } else {
        Ok(expr_filter_to_case(u64_p(a))? as usize as *mut PgNode)
    }
}
pub fn sift_vn_bind_agg_rs(
    a: *const PgNode,
    nonempty_groups: bool,
) -> Result<*mut PgNode, SiftError> {
    if aggref_is_plain_var_or_star(a.cast_mut())? {
        Ok(ptr::null_mut())
    } else {
        Ok(expr_bind_aggregate(u64_p(a), nonempty_groups)? as usize as *mut PgNode)
    }
}
fn pg_list_from_ptrs(nodes: &[*mut PgNode]) -> Result<*mut PgNode, SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let mut list = core::ptr::null_mut();
            for &item in nodes {
                list = sift_pg_base::pg::server::lappend(list, item.cast());
            }
            list.cast()
        })
    }
}
pub(crate) fn vn_rewrite_aggs_opts_impl(
    expr: *mut PgNode,
    rewrite: bool,
) -> Result<*mut PgNode, SiftError> {
    vn_rewrite_aggs(expr, rewrite)
}
pub(crate) fn vn_rewrite_tlist_opts_impl(
    tlist: *mut PgList,
    rewrite: bool,
) -> Result<*mut PgNode, SiftError> {
    let iter = unsafe { list_iter_ptr::<PgNode>(tlist.cast()) };
    let mut out_nodes = Vec::with_capacity(iter.len());
    for te in iter {
        let flags = pg_fields::target_info(te.cast_const());
        let sgref = ((flags >> 1) & 0xffff_ffff) as u32;
        let expr = pg_fields::target_expr(te.cast_const()).cast::<c_void>();
        let new_expr = if sgref != 0 {
            expr
        } else {
            vn_rewrite_aggs(expr.cast(), rewrite)?.cast()
        };
        out_nodes.push(ast::copy_entry(te.cast(), new_expr.cast())?);
    }
    pg_list_from_ptrs(&out_nodes)
}
pub(crate) fn vn_rewrite_target_opts_impl(
    target: *mut sift_abi::PgNode,
    rewrite: bool,
) -> Result<*mut PgNode, SiftError> {
    let exprs = ast::pathtarget_exprs(target)?.cast::<PgList>();
    let iter = unsafe { list_iter_ptr::<PgNode>(exprs.cast()) };
    let mut out_nodes = Vec::with_capacity(iter.len());
    for (i, e) in iter.enumerate() {
        let sgref = ast::pathtarget_exprs_fields(target, i as i64)?;
        out_nodes.push(if sgref != 0 {
            e
        } else {
            vn_rewrite_aggs(e.cast(), rewrite)?
        });
    }
    pg_list_from_ptrs(&out_nodes)
}
pub fn pgexpr_exec(e: u64) -> Result<bool, SiftError> {
    expr_executable(e)
}
pub fn pgexpr_exec_ptr(e: *const PgNode) -> Result<bool, SiftError> {
    expr_executable(u64_p(e))
}
pub fn strip_zero_interval(e: *const PgNode) -> Result<*const PgNode, SiftError> {
    Ok(expr_strip_zero_interval(u64_p(e))? as usize as *const PgNode)
}
pub fn pgexpr_plan_ok(
    root: *mut sift_abi::HostPlannerInfo,
    e: *const PgNode,
) -> Result<bool, SiftError> {
    expr_plan_ok(u64_pm(root), u64_p(e), false)
}
