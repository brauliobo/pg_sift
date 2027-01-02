//! Full Rust implementation of `src/agg/expr/{pg,num}.h`, replacing
//! `agg_plan_expr_eval.c` (676 LOC) and `agg_plan_expr_num.c` (387 LOC).
use crate::pg::planner_ints;

use crate::hooks::{pg_fields, pg_node_list};
use crate::pg::{NodeOpt, PlanRootOpt, opt_abi, tagged};
use crate::pg::{node_ptr, planner_list, planner_node, u64_ptr};
use crate::plan::cte::tree;
use crate::plan::join::pg::u64_p;
use crate::plan::s1::ast;
use crate::plan::s1::exec::executor;
use core::ffi::{CStr, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_pg_base::pg::borrow::{PgArray, PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::mcxt::with_current;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg as sys;

use sift_abi::pg::{BPCHAROID, DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID};
use sift_host::SiftError;

use crate::plan::expr::analyze::{
    expr_cache_ok, expr_case_count_pred, expr_collect_vars, expr_executable, expr_leader_only, expr_plan_coalesce,
    expr_plan_ok, expr_strip_zero_interval,
};
use crate::plan::expr::num_rewrite::{
    expr_bind_aggregate, expr_case_aggregate, expr_filter_to_case, expr_null_aggregate, expr_num_derive,
};
use sift_abi::agg::{SVEC_DATUM, SVEC_I64, SVEC_STRVIEW};
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec};
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftAggDerive, CSiftVxOut};
use sift_pg_agg_abi::crt_expr_eval::{CSiftAggPgExpr, MAX_COLS};
use sift_pg_agg_abi::f2_agg_two_core::CSiftAggPgIn;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};

use crate::plan::expr::coalesce::has_native_float_sum_avg;
use crate::plan::expr::eval::publish_result;
use sift_pg_agg_abi::value_cache::ValueCache;

use crate::abi::consts::SVD_PG_EXPR;
use crate::plan::consts::{
    F_AVG_FLOAT4, F_AVG_FLOAT8, F_SUM_FLOAT4_OID as F_SUM_FLOAT4, F_SUM_FLOAT8_OID as F_SUM_FLOAT8, SIFT_AGG_PGX_INTS,
    SVD_NUM_EXPR, TAG_AGGREF, TAG_CONST, TAG_LIST, TAG_VAR,
};
use sift_pg_agg_exec::consts::{SVD_CASE_STR, SVD_URL_HOST};

const WHY_CONST_GROUP: &CStr = c"its group keys read no column: the one group is a row of the process that read some";
const WHY_GENERIC_DIST: &CStr =
    c"a group key of a type the scan does not group by its bytes is held by codes of the process that read it";
const WHY_EXPR_UNSAFE: &CStr =
    c"an expression it computes reads a value the leader sets or runs a function that is not parallel safe";
const WHY_COND_UNSAFE: &CStr =
    c"a condition it tests reads a value the leader sets or runs a function that is not parallel safe";
const WHY_LIMIT_UNSAFE: &CStr =
    c"its LIMIT or OFFSET reads a value the leader sets or runs a function that is not parallel safe";

pub use sift_pg_agg_exec::shared::f2::preagg::CSiftAggPgItem;

fn leader_only(root: u64, node: NodeOpt<'_>) -> Result<bool, SiftError> {
    if node.is_none() {
        return Ok(false);
    }
    expr_leader_only(root, u64_p(node.as_ptr()))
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
    Ok(if x.res_native { info.1 as u32 } else { SVEC_DATUM })
}

pub fn pgexpr_item_at(s: &CSiftAggSpec, at: c_int, out: &mut CSiftAggPgItem) -> Result<(), SiftError> {
    let item = opt_abi(planner_list(&s.pgexpr.cast()).get((i64::from(at)) as usize)).as_ptr().cast::<PgList>();
    out.expr = opt_abi(planner_list(&item.cast()).get(0)).as_ptr().cast();
    let ints = opt_abi(planner_list(&item.cast()).get(1)).as_ptr().cast::<PgList>();
    let raw = ints as *mut PgNode;
    let mut it = planner_ints(&raw).iter();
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

pub fn pgexpr_vec_type(s: &CSiftAggSpec, d: &CSiftAggDerive) -> Result<u32, SiftError> {
    let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
    pgexpr_item_at(s, d.aux as c_int, &mut it)?;
    let info = ast::type_native(u64::from(it.restype))?;
    Ok(if info.0 != 0 { info.1 as u32 } else { SVEC_DATUM })
}

pub fn pgexpr_sourceless(s: &CSiftAggSpec, d: &CSiftAggDerive) -> Result<bool, SiftError> {
    if d.kind != SVD_PG_EXPR {
        return Ok(false);
    }
    let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
    pgexpr_item_at(s, d.aux as c_int, &mut it)?;
    Ok(it.nin == 0)
}

pub fn pgexpr_reset_cache(x: Option<&mut CSiftAggPgExpr>) -> Result<(), SiftError> {
    // SAFETY: `x` owns its `val_cache` and the cache's memory context.
    unsafe {
        if let Some(cache) = x.and_then(|x| x.val_cache.as_mut()) {
            crate::plan::host::pg::reset_context(cache.context().as_ptr().cast())?;
            *cache = ValueCache::new(cache.context(), cache.is_text())?;
        }
    }
    Ok(())
}

fn pgexpr_open_pg(
    cx: PgRef<'_, PgNode>,
    ps: NodeOpt<'_>,
    e: NodeOpt<'_>,
    xr: &mut CSiftAggPgExpr,
) -> Result<(), SiftError> {
    let cx_p = cx.as_ptr();
    let n = xr.nin.max(1);
    // SAFETY: `cx` is a live PostgreSQL `MemoryContext` and the expression supplies one type per input.
    let (slot, ec) = unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx_p.cast());
        let desc = sift_pg_base::pg::guard(|| {
            sift_pg_sys::pg::tuple_desc(n, |desc| {
                for i in 0..n {
                    let ty = if xr.nin == 0 { INT4OID } else { xr.inputs[i as usize].typid };
                    sift_pg_sys::pg::TupleDescInitEntry(desc, i as i16 + 1, ptr::null(), ty, -1, 0);
                }
            })
        })?
        .cast();
        let slot = crate::plan::host::pg::single_slot(desc, 0)?;
        let ec_ref = executor::expression_context(ps)?;
        let ec = ec_ref.node().as_ptr().cast::<sift_abi::PgExprContext>();
        executor::set_scan_tuple(ec_ref.node(), PgRef::from_raw(slot));
        let state = crate::plan::host::pg::init_expr(e.as_ptr(), ps.as_ptr())?;
        let ety = native_ast::expr_type(e.as_ptr().cast_const())?;
        let tb = ast::type_layout(ety)?;
        xr.slot = slot.cast();
        xr.econtext = ec;
        xr.state = state.cast();
        xr.eval_typlen = (tb & 0xffff) as u16 as i16;
        xr.eval_byval = ((tb >> 16) & 1) != 0;
        if !xr.eval_byval {
            let rcx = crate::plan::host::pg::create_context(cx_p, c"sift expression results".as_ptr().cast())?
                .cast::<sift_abi::HostMemCtx>();
            xr.result_cx = rcx;
        }
        (slot, ec)
    };
    let _ = (slot, ec);
    Ok(())
}

pub fn pgexpr_open<'pg>(
    cx: PgRef<'pg, PgNode>,
    ps: NodeOpt<'_>,
    e: NodeOpt<'_>,
    pin: &[CSiftAggPgIn],
) -> Result<PgRef<'pg, CSiftAggPgExpr>, SiftError> {
    let cx_p = cx.as_ptr();
    let nin = pin.len() as c_int;
    let xp = crate::plan::host::pg::context_zero(cx_p, size_of::<CSiftAggPgExpr>() as u64)?;
    let x = xp.cast::<CSiftAggPgExpr>();
    // SAFETY: `xp` was just zero-allocated in `cx` for one `CSiftAggPgExpr`, and optional `ValueCache` is allocated in `cx`.
    unsafe {
        let xr = &mut *x;
        xr.cx = cx_p.cast();
        xr.nin = nin;
        let n = pin.len().min(MAX_COLS);
        for (dst, &src) in xr.inputs[..n].iter_mut().zip(&pin[..n]) {
            let mut p = src;
            p.typid = native_ast::base_type(p.typid)? as u32;
            *dst = p;
        }
        pgexpr_open_pg(cx, ps, e, xr)?;
        expr_plan_coalesce(u64_p(e.as_ptr()), xr)?;
        if nin == 1 && matches!(xr.inputs[0].typid, TIMESTAMPOID | TIMESTAMPTZOID) {
            crate::plan::pb::qual_fuse::open_step(
                PgRef::from_raw(cx_p.cast()),
                tagged(e),
                PgRef::from_raw((&raw mut xr.step).cast()),
            )?;
        } else if nin == 1
            && !xr.coal.active
            && !(native_ast::volatile(e.as_ptr().cast_const())? != 0)
            && matches!(xr.inputs[0].typid, DATEOID | INT2OID | INT4OID | INT8OID | TEXTOID | VARCHAROID | BPCHAROID)
            && expr_cache_ok(u64_p(ps.as_ptr()), u64_p(e.as_ptr()))?
        {
            let cache = crate::plan::host::pg::context_zero(cx_p, size_of::<ValueCache<'static>>() as u64)?
                .cast::<ValueCache<'static>>();
            let ccx = crate::plan::host::pg::create_context(cx_p, c"sift expr cache".as_ptr().cast())?;
            let is_text = matches!(xr.inputs[0].typid, TEXTOID | VARCHAROID | BPCHAROID);
            cache.write(ValueCache::new(McxtRef::from_raw(ccx.cast()), is_text)?);
            xr.val_cache = cache;
        }
        PgRef::from_raw(x).ok_or_else(|| SiftError::invariant("missing batch expression"))
    }
}

pub fn pgexpr_of<'pg>(
    cx: PgRef<'pg, PgNode>,
    s: &CSiftAggSpec,
    d: &CSiftAggDerive,
    it: &CSiftAggPgItem,
    pin: &[CSiftAggPgIn],
) -> Result<PgRef<'pg, CSiftAggPgExpr>, SiftError> {
    if !s.exec.is_null() {
        // SAFETY: `s.exec` is a live aggregate executor handle when non-null.
        if let Some(cached) = unsafe {
            let cached = executor::aggregate_item(PgRef::from_raw(s.exec.cast()), d.aux as u64);
            PgRef::from_raw(u64_ptr(cached))
        } {
            return Ok(cached);
        }
    }
    let xp = pgexpr_open(cx, None, unsafe { PgRef::from_raw(it.expr.cast()) }, pin)?;
    // SAFETY: `xp` is a freshly opened `CSiftAggPgExpr`.
    unsafe { (*xp.as_ptr()).restype = it.restype };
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
    for step in crate::plan::host::client::list_ptrs(ew.cast()) {
        let item = if pg_fields::tag(planner_node(&step.cast())) == TAG_LIST {
            opt_abi(planner_list(&step.cast()).get(0)).as_ptr()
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

pub fn spec_expr_serial_why(root: NodeOpt<'_>, s: &CSiftAggSpec) -> Result<Option<&'static CStr>, SiftError> {
    let root_u = u64_p(root.as_ptr());
    let pgl = (s.pgexpr).cast::<PgList>();
    for item in crate::plan::host::client::list_ptrs(pgl.cast()).map(|p| p.cast::<PgList>()) {
        if leader_only(root_u, opt_abi(planner_list(&item.cast()).get(0)))? {
            return Ok(Some(WHY_EXPR_UNSAFE));
        }
    }
    // SAFETY: `s` holds live planner node pointers for its routes, quals, ext, and limits.
    unsafe {
        let mut route = s.route;
        while !route.is_null() {
            let out = ast::aggscoperoute_next_fields(PgRef::from_raw(route.cast()))?;
            if leader_only(root_u, out.1)? {
                return Ok(Some(WHY_COND_UNSAFE));
            }
            route = out.0.as_ptr().cast();
        }
        for expr in [s.vqual, s.filter, s.prune_array] {
            if leader_only(root_u, PgRef::from_raw(expr.cast()))? {
                return Ok(Some(WHY_COND_UNSAFE));
            }
        }
        if let Some(ext) = s.ext.as_ref()
            && (!ext.test_inits.is_null() || leader_only(root_u, PgRef::from_raw(node_ptr(ext_exprs(ext)?)))?)
        {
            return Ok(Some(WHY_COND_UNSAFE));
        }
        if ast::parallel_safe(root, PgRef::from_raw(s.indexqual.cast()))? == 0 {
            return Ok(Some(WHY_COND_UNSAFE));
        }
        for expr in [s.topk_count, s.skip] {
            if leader_only(root_u, PgRef::from_raw(expr.cast()))? {
                return Ok(Some(WHY_LIMIT_UNSAFE));
            }
        }
    }
    Ok(None)
}

fn aggref_is_plain_var_or_star(a: NodeOpt<'_>) -> Result<bool, SiftError> {
    if a.is_none() {
        return Ok(true);
    }
    if !pg_fields::agg_filter(planner_node(&a.as_ptr().cast())).as_ptr().is_null() {
        return Ok(false);
    }
    let args = pg_fields::agg_args(crate::plan::fields::typed(a)).as_ptr().cast::<PgList>();
    if args.is_null() {
        return Ok(true);
    }
    if (planner_list(&args.cast()).len() as u64) == 1 {
        let te = opt_abi(planner_list(&args.cast()).get(0)).as_ptr().cast::<PgNode>();
        let expr = pg_fields::target_expr(planner_node(&te.cast())).as_ptr();
        return Ok(pg_fields::tag(planner_node(&expr.cast())) == TAG_VAR);
    }
    Ok(false)
}

pub fn pgexpr_renumber(
    e: NodeOpt<'_>,
    relid: u64,
    elem_relid: u64,
    vars: PgListRef<'_, sys::Var>,
) -> Result<u64, SiftError> {
    tree::mutate(e, None, |x| {
        let Some(var) = crate::plan::fields::typed::<sys::Var>(x) else { return Ok(None) };
        let vno = var.varno() as u32;
        if vno != relid as u32 && (elem_relid == 0 || vno != elem_relid as u32) {
            return Ok(None);
        }
        for (k, w) in vars.iter().enumerate() {
            if w.is_some_and(|v| v.varno() == var.varno() && v.varattno() == var.varattno()) {
                let copy = with_current(|memory| ast::copy(memory, x, k as i64 + 1).map(PgRef::as_ptr))?;
                return Ok(Some(unsafe { PgRef::from_raw(copy) }));
            }
        }
        Err(SiftError::invalid("a column of an expression of the aggregate scan is not among its inputs"))
    })
    .map(|node| u64_p(node.as_ptr()))
}

fn num_mut_step(n: NodeOpt<'_>, rewrite: fn(u64) -> Result<u64, SiftError>) -> Result<NodeOpt<'_>, SiftError> {
    tree::mutate(n, None, |x| {
        if pg_fields::tag(tagged(x)) == TAG_AGGREF {
            let r = if aggref_is_plain_var_or_star(x)? {
                native_ast::copy(x.as_ptr())?
            } else {
                rewrite(u64_p(x.as_ptr()))?
            };
            if r != 0 {
                return Ok(Some(super::analyze::nref(r)));
            }
        }
        Ok(None)
    })
}

pub(crate) fn vn_rewrite_aggs_opts_impl(expr: NodeOpt<'_>, rewrite: bool) -> Result<NodeOpt<'_>, SiftError> {
    if !rewrite || expr.is_none() {
        return Ok(expr);
    }
    let tag = pg_fields::tag(tagged(expr));
    if tag == TAG_VAR || tag == TAG_CONST || (tag == TAG_AGGREF && aggref_is_plain_var_or_star(expr)?) {
        return Ok(expr);
    }
    let cases = num_mut_step(expr, expr_case_aggregate)?;
    let normalized = num_mut_step(cases, expr_null_aggregate)?;
    crate::plan::rewrites::offset_sums::collapse_offset_sums_impl(tagged(normalized))
}

pub fn derive_vec_type(spec: &CSiftAggSpec, derive: &CSiftAggDerive) -> Result<u32, SiftError> {
    Ok(match derive.kind {
        SVD_PG_EXPR => pgexpr_vec_type(spec, derive)?,
        SVD_URL_HOST | SVD_CASE_STR => SVEC_STRVIEW,
        _ => SVEC_I64,
    })
}
pub fn case_count_pred(e: NodeOpt<'_>, sum: bool) -> Result<(NodeOpt<'_>, NodeOpt<'_>), SiftError> {
    let (pred, res) = expr_case_count_pred(u64_p(e.as_ptr()), sum)?.unwrap_or_default();
    Ok((super::analyze::nref(pred), super::analyze::nref(res)))
}
pub fn pgexpr_vars(e: NodeOpt<'_>, relid: u32, elem_relid: u32) -> Result<(bool, PgListRef<'_, sys::Var>), SiftError> {
    let (vars, ok) = expr_collect_vars(u64_p(e.as_ptr()), relid, elem_relid)?;
    Ok((ok, unsafe { PgListRef::from_raw(u64_ptr(vars)) }))
}
#[allow(clippy::too_many_arguments)]
pub fn pgexpr_derive_of(
    root: PlanRootOpt<'_>,
    rs: NodeOpt<'_>,
    relid: u32,
    e: NodeOpt<'_>,
    needs_col: bool,
    d: &mut CSiftAggDerive,
    restype_out: Option<&mut u32>,
    items_slot: &mut NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let elem_relid = ast::aggresolver_elem_relid(rs)?;
    if pg_fields::tag(tagged(e)) == TAG_VAR || !expr_plan_ok(u64_p(root.as_ptr()), u64_p(e.as_ptr()), false)? {
        return Ok(false);
    }
    let (vars, vok) = expr_collect_vars(u64_p(e.as_ptr()), relid, elem_relid as u32)?;
    if !vok || (vars == 0 && needs_col) {
        return Ok(false);
    }
    let rt = native_ast::base_type(native_ast::expr_type(e.as_ptr())? as u32)? as u32;
    with_current(|memory| {
        let mut ints = ast::int_list(memory, u64::from(rt))?;
        let vl = unsafe { PgListRef::<sys::Var>::from_raw(u64_ptr(vars)) };
        for (i, v) in vl.iter().enumerate() {
            let mut col = CSiftAggCol::default();
            let res = ast::ast_u2p(rs, opt_abi(v), unsafe { PgRef::from_raw((&raw mut col).cast()) })?;
            if res.0 == 0 {
                return Ok(false);
            }
            if i == 0 {
                d.src = col;
            }
            ints = ast::append_int(
                memory,
                Some(ints),
                res.1,
                u64::from(col.typid),
                col.scale as u32 as u64,
                u64::from(col.src),
                col.slot as u32 as u64,
            )?;
        }
        let renum = pgexpr_renumber(e, u64::from(relid), elem_relid, vl)?;
        let item = ast::list2(memory, renum, Some(ints))?.as_ptr();
        let items = items_slot.as_ptr().cast::<PgList>();
        let nitems = planner_list(&items.cast()).len() as i64;
        let mut at = nitems;
        for idx in 0..nitems {
            let seen = opt_abi(planner_list(&items.cast()).get((idx) as usize)).as_ptr();
            if native_ast::equal(seen.cast_const(), item.cast_const())? != 0 {
                at = idx;
                break;
            }
        }
        if at == nitems {
            *items_slot = unsafe { PgRef::from_raw(ast::append(items.cast(), item.cast())?) };
        }
        d.kind = SVD_PG_EXPR;
        d.aux = at;
        if let Some(out_rt) = restype_out {
            *out_rt = rt;
        }
        Ok(true)
    })
}
pub fn spec_pg_inputs(s: &CSiftAggSpec) -> Result<c_int, SiftError> {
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
pub fn spec_serial_why(root: PlanRootOpt<'_>, s: &CSiftAggSpec) -> Result<Option<&'static CStr>, SiftError> {
    if s.constant_groups {
        return Ok(Some(WHY_CONST_GROUP));
    }
    let mut distinct = false;
    for j in 0..s.calls.len() {
        let kind = s.calls[j].kind;
        if ast::kind_distinct(u64::from(kind))? != 0 {
            distinct = true;
            break;
        }
    }
    if distinct {
        for key in &*s.keys {
            if crate::plan::node::datum::key_is_generic(s, key)? {
                return Ok(Some(WHY_GENERIC_DIST));
            }
        }
    }
    spec_expr_serial_why(opt_abi(root), s)
}
pub(super) fn derived_vector_type(x: &CSiftAggPgExpr) -> Result<u32, SiftError> {
    Ok(if x.res_native { ast::type_native(u64::from(x.restype))?.1 as u32 } else { SVEC_DATUM })
}
pub fn pgexpr_derive_end(
    x: &CSiftAggPgExpr,
    bs: &CSiftBatchSel,
    all_valid: bool,
    out: &mut CSiftVxOut,
) -> Result<(), SiftError> {
    publish_result(x, derived_vector_type(x)?, bs, all_valid, out)
}
pub fn pgexpr_derive_begin(x: &mut CSiftAggPgExpr, out: &mut CSiftVxOut) -> Result<(), SiftError> {
    let _ = crate::plan::host::pg::ast_check_stack()?;
    let _ = pgexpr_resolve(x)?;
    if !x.result_cx.is_null() {
        let _ = crate::plan::host::pg::reset_context(x.result_cx.cast())?;
    }
    out.valid.fill(0);
    Ok(())
}
pub fn pgexpr_bind<'pg>(
    cx: PgRef<'pg, PgNode>,
    s: &CSiftAggSpec,
    d: &CSiftAggDerive,
    col_fn: sift_pg_agg_exec::shared::plan::abi_unnest::SiftAggBqCol,
    arg: NodeOpt<'_>,
    in_out: &mut [Option<PgRef<'pg, CSiftVec>>],
) -> Result<PgRef<'pg, CSiftAggPgExpr>, SiftError> {
    let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
    pgexpr_item_at(s, d.aux as c_int, &mut it)?;
    let nin = (it.nin.max(0) as usize).min(MAX_COLS);
    let mut pin = [CSiftAggPgIn { typid: 0, scale: 0 }; MAX_COLS];
    for i in 0..nin {
        let c = &it.col[i];
        let col = sift_pg_agg_exec::shared::plan::abi_unnest::CSiftAggInCol {
            attno: c.attno as i16,
            typid: c.typid,
            scale: c.scale as i16,
            ..Default::default()
        };
        in_out[i] =
            unsafe { PgRef::from_raw(sift_pg_base::pg::pg_try_call(|| col_fn(arg.as_ptr().cast(), &col))?.cast_mut()) };
        pin[i] = CSiftAggPgIn { typid: c.typid, scale: c.scale };
    }
    pgexpr_of(cx, s, d, &it, &pin[..nin])
}
pub fn has_float_sum_avg(s: &CSiftAggSpec) -> Result<bool, SiftError> {
    if has_native_float_sum_avg(s) {
        return Ok(true);
    }
    let list = if !s.gen_written.is_null() { s.gen_written.cast::<PgList>() } else { s.genref.cast::<PgList>() };
    for i in 0..(planner_list(&list.cast()).len() as i64) {
        let a = opt_abi(planner_list(&list.cast()).get((i) as usize)).as_ptr();
        let fnoid = pg_fields::agg_info(planner_node(&a.cast())) as u32;
        if matches!(fnoid, F_SUM_FLOAT4 | F_SUM_FLOAT8 | F_AVG_FLOAT4 | F_AVG_FLOAT8) {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(crate) fn sift_vn_derive_of_rs(
    rs: &crate::plan::abi::rewrite::CSiftAggResolver,
    e: PgRef<'_, sys::Node>,
    d: &mut CSiftAggDerive,
) -> Result<bool, SiftError> {
    let max_fac = ast::store_settings()? as usize;
    let Some((facs, cols, scale)) = expr_num_derive(ptr::from_ref(rs) as u64, e.as_ptr() as u64, max_fac)? else {
        return Ok(false);
    };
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
pub fn sift_vn_filter_to_case_rs(a: NodeOpt<'_>) -> Result<NodeOpt<'_>, SiftError> {
    if pg_fields::agg_filter(crate::plan::fields::typed(a)).is_none() {
        return Ok(None);
    }
    Ok(super::analyze::nref(expr_filter_to_case(u64_p(a.as_ptr()))?))
}
pub fn sift_vn_bind_agg_rs(a: NodeOpt<'_>, nonempty_groups: bool) -> Result<NodeOpt<'_>, SiftError> {
    if aggref_is_plain_var_or_star(a)? {
        return Ok(None);
    }
    Ok(super::analyze::nref(expr_bind_aggregate(u64_p(a.as_ptr()), nonempty_groups)?))
}
pub(crate) fn vn_rewrite_tlist_opts_impl(tlist: NodeOpt<'_>, rewrite: bool) -> Result<NodeOpt<'_>, SiftError> {
    let entries = crate::plan::cte::leaf::node_list(tlist);
    let mut out_nodes = Vec::with_capacity(entries.len());
    for entry in entries.iter() {
        let te = crate::plan::fields::required::<sys::TargetEntry>(entry)?;
        let expr = pg_fields::target_expr(Some(te));
        let new_expr = if te.ressortgroupref() != 0 { expr } else { vn_rewrite_aggs_opts_impl(expr, rewrite)? };
        let copy = with_current(|memory| ast::copy_entry(memory, entry, new_expr).map(PgRef::as_ptr))?;
        out_nodes.push(unsafe { PgRef::from_raw(copy) });
    }
    crate::plan::bridge::pg_ast::pg_list_from(out_nodes)
}
pub(crate) fn vn_rewrite_target_opts_impl(
    target: Option<PgRef<'_, sys::PathTarget>>,
    rewrite: bool,
) -> Result<NodeOpt<'_>, SiftError> {
    let Some(target) = target else { return Ok(None) };
    let exprs = target.exprs();
    let refs = unsafe { PgArray::from_raw(target.sortgrouprefs(), exprs.len() as i32) };
    let mut out_nodes = Vec::with_capacity(exprs.len());
    for (i, expr) in exprs.iter().enumerate() {
        let e = opt_abi(expr);
        out_nodes.push(if refs.get(i).unwrap_or_default() != 0 { e } else { vn_rewrite_aggs_opts_impl(e, rewrite)? });
    }
    crate::plan::bridge::pg_ast::pg_list_from(out_nodes)
}
pub fn pgexpr_exec(e: u64) -> Result<bool, SiftError> {
    expr_executable(e)
}
pub fn pgexpr_exec_ptr(e: NodeOpt<'_>) -> Result<bool, SiftError> {
    expr_executable(u64_p(e.as_ptr()))
}
pub fn strip_zero_interval(e: NodeOpt<'_>) -> Result<NodeOpt<'_>, SiftError> {
    Ok(super::analyze::nref(expr_strip_zero_interval(u64_p(e.as_ptr()))?))
}
pub fn pgexpr_plan_ok(root: PlanRootOpt<'_>, e: NodeOpt<'_>) -> Result<bool, SiftError> {
    expr_plan_ok(u64_p(root.as_ptr()), u64_p(e.as_ptr()), false)
}
