//! Full Rust implementation of `src/agg/expr/{pg,num}.h`, replacing
//! `agg_plan_expr_eval.c` (676 LOC) and `agg_plan_expr_num.c` (387 LOC).

use crate::hooks::{pg_fields, pg_node_list};
use crate::pg::NodeOpt;
use crate::plan::cte::tree;
use crate::plan::join::pg::u64_p;
use crate::plan::s1::ast;
use crate::plan::s1::exec::executor;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostPlannerInfo, PgList, PgNode};
use sift_pg_base::pg::borrow::{PgArray, PgRef, PgRefOpt};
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

fn leader_only(root: u64, node: *mut PgNode) -> Result<bool, SiftError> {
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
    Ok(if x.res_native { info.1 as u32 } else { SVEC_DATUM })
}

pub fn pgexpr_item_at(s: &CSiftAggSpec, at: c_int, out: &mut CSiftAggPgItem) -> Result<(), SiftError> {
    let item = pg_fields::nth(s.pgexpr as *const _, i64::from(at)).cast::<PgList>();
    out.expr = pg_fields::nth(item.cast_const(), 0).cast();
    let ints = pg_fields::nth(item.cast_const(), 1).cast::<PgList>();
    let mut it = crate::plan::host::client::list_ints(ints.cast());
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
    e: *mut PgNode,
    xr: &mut CSiftAggPgExpr,
) -> Result<(), SiftError> {
    let cx_p = cx.as_ptr();
    // SAFETY: `cx` is a live PostgreSQL `MemoryContext`.
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx_p.cast()) };
    let n = xr.nin.max(1) as u64;
    let desc = crate::plan::host::pg::template_desc(n as i64)?;
    if xr.nin == 0 {
        let _ = unsafe { executor::init_attribute(PgRef::from_raw(desc), 1, None, u64::from(INT4OID), -1) }?;
    } else {
        for i in 0..(xr.nin as usize) {
            let _ = unsafe {
                executor::init_attribute(PgRef::from_raw(desc), (i + 1) as u64, None, u64::from(xr.inputs[i].typid), -1)
            }?;
        }
    }
    let _ = executor::finish_tuple_desc(unsafe { PgRef::from_raw(desc) })?;
    let slot = crate::plan::host::pg::single_slot(desc, 0)?;
    let ec = executor::expression_context(ps)?.node().as_ptr().cast::<sift_abi::PgExprContext>();
    let _ = executor::set_scan_tuple(unsafe { PgRef::from_raw(ec.cast()) }, unsafe { PgRef::from_raw(slot) });
    let state = crate::plan::host::pg::init_expr(e.cast(), ps.as_ptr())?;
    let ety = native_ast::expr_type(e.cast_const())?;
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
    Ok(())
}

pub fn pgexpr_open(
    cx: PgRef<'_, PgNode>,
    ps: NodeOpt<'_>,
    e: *mut PgNode,
    pin: &[CSiftAggPgIn],
) -> Result<*mut CSiftAggPgExpr, SiftError> {
    let cx_p = cx.as_ptr();
    let nin = pin.len() as c_int;
    let xp = crate::plan::host::pg::context_zero(cx_p, size_of::<CSiftAggPgExpr>() as u64)?;
    let x = xp.cast::<CSiftAggPgExpr>();
    // SAFETY: `xp` was just zero-allocated in `cx` for one `CSiftAggPgExpr`.
    let xr = unsafe { &mut *x };
    xr.cx = cx_p.cast();
    xr.nin = nin;
    let n = pin.len().min(MAX_COLS);
    for (dst, &src) in xr.inputs[..n].iter_mut().zip(&pin[..n]) {
        let mut p = src;
        p.typid = native_ast::base_type(p.typid)? as u32;
        *dst = p;
    }
    pgexpr_open_pg(cx, ps, e, xr)?;
    expr_plan_coalesce(e.expose_provenance() as u64, xr)?;
    if nin == 1 && matches!(xr.inputs[0].typid, TIMESTAMPOID | TIMESTAMPTZOID) {
        unsafe {
            crate::plan::pb::qual_fuse::open_step(
                PgRef::from_raw(cx_p.cast()),
                PgRef::from_raw(e.cast()),
                PgRef::from_raw((&raw mut xr.step).cast()),
            )
        }?;
    } else if nin == 1
        && !xr.coal.active
        && !(native_ast::volatile(e.cast_const())? != 0)
        && matches!(xr.inputs[0].typid, DATEOID | INT2OID | INT4OID | INT8OID | TEXTOID | VARCHAROID | BPCHAROID)
        && expr_cache_ok(u64_p(ps.as_ptr()), e.expose_provenance() as u64)?
    {
        let cache = crate::plan::host::pg::context_zero(cx_p, size_of::<ValueCache<'static>>() as u64)?
            .cast::<ValueCache<'static>>();
        let ccx = crate::plan::host::pg::create_context(cx_p, c"sift expr cache".as_ptr().cast())?;
        let is_text = matches!(xr.inputs[0].typid, TEXTOID | VARCHAROID | BPCHAROID);
        // SAFETY: `cache` was just allocated with `size_of::<ValueCache<'static>>()` bytes in `cx`.
        unsafe { cache.write(ValueCache::new(McxtRef::from_raw(ccx.cast()), is_text)?) };
        xr.val_cache = cache;
    }
    Ok(x)
}

pub fn pgexpr_of(
    cx: PgRef<'_, PgNode>,
    s: &CSiftAggSpec,
    d: &CSiftAggDerive,
    it: &CSiftAggPgItem,
    pin: &[CSiftAggPgIn],
) -> Result<*mut CSiftAggPgExpr, SiftError> {
    if !s.exec.is_null() {
        let cached = executor::aggregate_item(unsafe { PgRef::from_raw(s.exec.cast()) }, d.aux as u64);
        if cached != 0 {
            return Ok(crate::pg::u64_ptr::<CSiftAggPgExpr>(cached));
        }
    }
    let xp = pgexpr_open(cx, None, it.expr.cast(), pin)?;
    // SAFETY: `xp` is a freshly opened `CSiftAggPgExpr`.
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
    for step in crate::plan::host::client::list_ptrs(ew.cast()) {
        let item = if pg_fields::tag(step.cast()) == TAG_LIST { pg_fields::nth(step.cast(), 0) } else { step };
        nodes.push((item) as usize as u64);
    }
    for d in 0..(x.ndims.max(0) as usize).min(x.on.len()) {
        nodes.push((x.on[d]) as usize as u64);
    }
    pg_node_list(&nodes, false)
}

pub fn spec_expr_serial_why(root: NodeOpt<'_>, s: &CSiftAggSpec) -> Result<*const c_char, SiftError> {
    let root_u = u64_p(root.as_ptr());
    let pgl = (s.pgexpr).cast::<PgList>();
    for item in crate::plan::host::client::list_ptrs(pgl.cast()).map(|p| p.cast::<PgList>()) {
        if leader_only(root_u, pg_fields::nth(item.cast_const(), 0))? {
            return Ok(WHY_EXPR_UNSAFE.as_ptr());
        }
    }
    let mut route = s.route;
    while !route.is_null() {
        let out = ast::aggscoperoute_next_fields(unsafe { PgRef::from_raw(route.cast()) })?;
        if leader_only(root_u, out.1.as_ptr())? {
            return Ok(WHY_COND_UNSAFE.as_ptr());
        }
        route = out.0.as_ptr().cast();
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
        if !ext.test_inits.is_null() || leader_only(root_u, crate::pg::node_ptr(ext_exprs(ext)?))? {
            return Ok(WHY_COND_UNSAFE.as_ptr());
        }
    }
    let ps_io = ast::parallel_safe(root, unsafe { PgRef::from_raw(s.indexqual.cast()) })?;
    if ps_io == 0 {
        return Ok(WHY_COND_UNSAFE.as_ptr());
    }
    if leader_only(root_u, s.topk_count.cast())? || leader_only(root_u, s.skip.cast())? {
        return Ok(WHY_LIMIT_UNSAFE.as_ptr());
    }
    Ok(ptr::null())
}

fn aggref_is_plain_var_or_star(a: NodeOpt<'_>) -> Result<bool, SiftError> {
    if a.is_none() {
        return Ok(true);
    }
    if !pg_fields::agg_filter(a.as_ptr().cast_const()).is_null() {
        return Ok(false);
    }
    let args = pg_fields::agg_args(a).cast::<PgList>();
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

pub fn pgexpr_renumber(e: *mut PgNode, relid: u64, elem_relid: u64, vars: *mut PgNode) -> Result<u64, SiftError> {
    if e.is_null() {
        return Ok(0);
    }
    let ctx = RenumCtx { relid: relid as u32, elem_relid: elem_relid as u32, vars: vars.cast() };
    renum_step(e, &ctx)
}

fn renum_step(n: *mut PgNode, ctx: &RenumCtx) -> Result<u64, SiftError> {
    tree::mutate_expr(n, &mut |x| {
        if pg_fields::tag(x.cast_const()) == TAG_VAR {
            let vp = pg_fields::var_info(x.cast_const());
            let vno = (vp & 0xffff) as u32;
            let vatt = ((vp >> 16) & 0xffff) as i16;
            if vno == ctx.relid || (ctx.elem_relid != 0 && vno == ctx.elem_relid) {
                for (k, w) in crate::plan::host::client::list_ptrs(ctx.vars.cast()).enumerate() {
                    let wp = pg_fields::var_info(w.cast_const());
                    if (wp & 0xffff) as u32 == vno && ((wp >> 16) & 0xffff) as i16 == vatt {
                        return Ok(Some(with_current(|memory| {
                            ast::copy(memory, unsafe { PgRef::from_raw(x) }, k as i64 + 1).map(|node| node.as_ptr())
                        })?));
                    }
                }
                return Err(SiftError::invalid(
                    "a column of an expression of the aggregate scan is not among its inputs",
                ));
            }
        }
        Ok(None)
    })
    .map(|p| crate::plan::join::pg::u64_p(p))
}

fn num_mut_step(n: *mut PgNode, rewrite: fn(u64) -> Result<u64, SiftError>) -> Result<u64, SiftError> {
    tree::mutate_expr(n, &mut |x| {
        if pg_fields::tag(x.cast_const()) == TAG_AGGREF {
            let r = if aggref_is_plain_var_or_star(unsafe { PgRef::from_raw(x) })? {
                native_ast::copy(x.cast_const())?
            } else {
                rewrite(crate::plan::join::pg::u64_p(x))?
            };
            if r != 0 {
                return Ok(Some(crate::pg::node_ptr(r)));
            }
        }
        Ok(None)
    })
    .map(|p| crate::plan::join::pg::u64_p(p))
}

fn vn_rewrite_aggs(expr: *mut PgNode, rewrite: bool) -> Result<*mut PgNode, SiftError> {
    if !rewrite || expr.is_null() {
        return Ok(expr.cast());
    }
    let tag = pg_fields::tag(expr.cast_const());
    if tag == TAG_VAR
        || tag == TAG_CONST
        || (tag == TAG_AGGREF && aggref_is_plain_var_or_star(unsafe { PgRef::from_raw(expr) })?)
    {
        return Ok(expr.cast());
    }
    let m3 = crate::pg::node_ptr(num_mut_step(expr.cast(), expr_case_aggregate)?);
    let m4 = crate::pg::node_ptr(num_mut_step(m3, expr_null_aggregate)?);
    // SAFETY: both mutation passes return nodes owned by this expression context.
    crate::plan::rewrites::offset_sums::collapse_offset_sums_impl(unsafe { PgRef::from_raw(m4.cast()) })
        .map(sift_pg_base::pg::borrow::PgRefOpt::as_ptr)
}

pub fn derive_vec_type(spec: &CSiftAggSpec, derive: &CSiftAggDerive) -> Result<u32, SiftError> {
    Ok(match derive.kind {
        SVD_PG_EXPR => pgexpr_vec_type(spec, derive)?,
        SVD_URL_HOST | SVD_CASE_STR => SVEC_STRVIEW,
        _ => SVEC_I64,
    })
}
pub fn case_count_pred(e: *const PgNode, sum: bool) -> Result<(*const PgNode, *const PgNode), SiftError> {
    let (pred, res) = expr_case_count_pred(u64_p(e), sum)?.unwrap_or_default();
    Ok((crate::pg::u64_const::<PgNode>(pred), crate::pg::u64_const::<PgNode>(res)))
}
pub fn pgexpr_vars(e: *const PgNode, relid: u32, elem_relid: u32) -> Result<(bool, *mut PgList), SiftError> {
    let (vars, ok) = expr_collect_vars(u64_p(e), relid, elem_relid)?;
    Ok((ok, crate::pg::u64_ptr::<PgList>(vars)))
}
#[allow(clippy::too_many_arguments)]
pub fn pgexpr_derive_of(
    root: *mut HostPlannerInfo,
    rs: NodeOpt<'_>,
    relid: u32,
    e: *mut PgNode,
    needs_col: bool,
    d: &mut CSiftAggDerive,
    restype_out: Option<&mut u32>,
    items_slot: &mut *mut PgNode,
) -> Result<bool, SiftError> {
    let elem_relid = ast::aggresolver_elem_relid(rs)?;
    if pg_fields::tag(e.cast_const()) == TAG_VAR || !expr_plan_ok(u64_p(root), e.expose_provenance() as u64, false)? {
        return Ok(false);
    }
    let (vars, vok) = expr_collect_vars(e.expose_provenance() as u64, relid, elem_relid as u32)?;
    if !vok || (vars == 0 && needs_col) {
        return Ok(false);
    }
    let rt = native_ast::base_type(native_ast::expr_type(e.cast_const())? as u32)? as u32;
    let mut ints = with_current(|memory| ast::int_list(memory, u64::from(rt)).map(|node| node.as_ptr()))?;
    let vl = crate::pg::u64_const::<PgList>(vars);
    for i in 0..(pg_fields::length(vl) as i64) {
        let v = pg_fields::nth(vl, i);
        let mut col = CSiftAggCol::default();
        let res = ast::ast_u2p(rs, unsafe { PgRef::from_raw(v) }, unsafe { PgRef::from_raw((&raw mut col).cast()) })?;
        if res.0 == 0 {
            return Ok(false);
        }
        if i == 0 {
            d.src = col;
        }
        ints = with_current(|memory| {
            ast::append_int(
                memory,
                unsafe { PgRef::from_raw(ints) },
                res.1,
                u64::from(col.typid),
                col.scale as u32 as u64,
                u64::from(col.src),
                col.slot as u32 as u64,
            )
            .map(|node| node.as_ptr())
        })?;
    }
    let renum = pgexpr_renumber(e, u64::from(relid), elem_relid, crate::pg::node_ptr(vars))?;
    let item =
        with_current(|memory| ast::list2(memory, renum, unsafe { PgRef::from_raw(ints) }).map(|node| node.as_ptr()))?
            .cast::<PgNode>();
    let items = (*items_slot).cast::<PgList>();
    let nitems = pg_fields::length(items.cast_const()) as i64;
    let mut at = nitems;
    for idx in 0..nitems {
        let seen = pg_fields::nth(items.cast_const(), idx);
        if native_ast::equal(seen.cast_const(), item.cast_const())? != 0 {
            at = idx;
            break;
        }
    }
    if at == nitems {
        *items_slot = ast::append(items.cast(), item.cast())?;
    }
    d.kind = SVD_PG_EXPR;
    d.aux = at;
    if let Some(out_rt) = restype_out {
        *out_rt = rt;
    }
    Ok(true)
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
pub fn spec_serial_why(root: *mut HostPlannerInfo, s: &CSiftAggSpec) -> Result<*const c_char, SiftError> {
    if s.constant_groups {
        return Ok(WHY_CONST_GROUP.as_ptr());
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
                return Ok(WHY_GENERIC_DIST.as_ptr());
            }
        }
    }
    spec_expr_serial_why(unsafe { PgRef::from_raw(root.cast()) }, s)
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
pub fn pgexpr_bind(
    cx: PgRef<'_, PgNode>,
    s: &CSiftAggSpec,
    d: &CSiftAggDerive,
    col_fn: sift_pg_agg_exec::shared::plan::abi_unnest::SiftAggBqCol,
    arg: NodeOpt<'_>,
    in_out: &mut [*const CSiftVec],
) -> Result<*mut CSiftAggPgExpr, SiftError> {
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
        in_out[i] = unsafe { sift_pg_base::pg::pg_try_call(|| col_fn(arg.as_ptr().cast(), &col)) }?;
        pin[i] = CSiftAggPgIn { typid: c.typid, scale: c.scale };
    }
    pgexpr_of(cx, s, d, &it, &pin[..nin])
}
pub fn has_float_sum_avg(s: &CSiftAggSpec) -> Result<bool, SiftError> {
    if has_native_float_sum_avg(s) {
        return Ok(true);
    }
    let list = if !s.gen_written.is_null() { s.gen_written.cast::<PgList>() } else { s.genref.cast::<PgList>() };
    for i in 0..(pg_fields::length(list.cast_const()) as i64) {
        let a = pg_fields::nth(list.cast_const(), i);
        let fnoid = pg_fields::agg_info(a.cast_const()) as u32;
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
pub fn sift_vn_filter_to_case_rs(a: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    if a.is_none() || pg_fields::agg_filter(a.as_ptr()).is_null() {
        Ok(ptr::null_mut())
    } else {
        Ok(crate::pg::node_ptr(expr_filter_to_case(u64_p(a.as_ptr()))?))
    }
}
pub fn sift_vn_bind_agg_rs(a: NodeOpt<'_>, nonempty_groups: bool) -> Result<*mut PgNode, SiftError> {
    if aggref_is_plain_var_or_star(a)? {
        Ok(ptr::null_mut())
    } else {
        Ok(crate::pg::node_ptr(expr_bind_aggregate(u64_p(a.as_ptr()), nonempty_groups)?))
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
pub(crate) fn vn_rewrite_aggs_opts_impl(expr: *mut PgNode, rewrite: bool) -> Result<*mut PgNode, SiftError> {
    vn_rewrite_aggs(expr, rewrite)
}
pub(crate) fn vn_rewrite_tlist_opts_impl(tlist: *mut PgList, rewrite: bool) -> Result<*mut PgNode, SiftError> {
    let n = pg_fields::length(tlist.cast_const()) as usize;
    let mut out_nodes = Vec::with_capacity(n);
    for i in 0..n {
        let te = pg_fields::nth(tlist.cast_const(), i as i64);
        let flags = pg_fields::target_info(te.cast_const());
        let sgref = ((flags >> 1) & 0xffff_ffff) as u32;
        let expr = pg_fields::target_expr(te.cast_const()).cast::<c_void>();
        let new_expr = if sgref != 0 { expr } else { vn_rewrite_aggs(expr.cast(), rewrite)?.cast() };
        out_nodes.push(unsafe {
            with_current(|memory| {
                ast::copy_entry(memory, PgRef::from_raw(te.cast()), PgRef::from_raw(new_expr.cast()))
                    .map(|node| node.as_ptr())
            })
        }?);
    }
    pg_list_from_ptrs(&out_nodes)
}
pub(crate) fn vn_rewrite_target_opts_impl(
    target: Option<PgRef<'_, sys::PathTarget>>,
    rewrite: bool,
) -> Result<*mut PgNode, SiftError> {
    let Some(target) = target else { return Ok(ptr::null_mut()) };
    let exprs = target.exprs();
    // SAFETY: when present, sortgrouprefs has one entry per target expression.
    let refs = unsafe { PgArray::from_raw(target.sortgrouprefs(), exprs.len() as i32) };
    let mut out_nodes = Vec::with_capacity(exprs.len());
    for (i, expr) in exprs.iter().enumerate() {
        let e = expr.map_or(ptr::null_mut(), |n| n.as_ptr().cast());
        out_nodes.push(if refs.get(i).unwrap_or_default() != 0 { e } else { vn_rewrite_aggs(e, rewrite)? });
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
    Ok(crate::pg::u64_const::<PgNode>(expr_strip_zero_interval(u64_p(e))?))
}
pub fn pgexpr_plan_ok(root: *mut HostPlannerInfo, e: *const PgNode) -> Result<bool, SiftError> {
    expr_plan_ok(u64_p(root), u64_p(e), false)
}
