//! Full Rust implementation of `src/agg/expr/{pg,num}.h`, replacing
//! `agg_plan_expr_eval.c` (676 LOC) and `agg_plan_expr_num.c` (387 LOC).

use crate::hooks::pg_fields;
use crate::plan::cte::tree;
use crate::plan::s1::ast;
use crate::plan::s1::exec::executor;
use core::ffi::c_void;
use core::ffi::{CStr, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_pg_base::host_result;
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
use crate::plan::s1::host::S1Io;
use sift_pg_agg_abi::expr_coalesce::{CSiftValCache, CSiftValSlot};

use crate::abi::consts::SVD_PG_EXPR;
use crate::plan::consts::SIFT_AGG_PGX_INTS;
use crate::plan::consts::SVD_NUM_EXPR;
use sift_pg_agg_exec::consts::SVD_CASE_STR;
use sift_pg_agg_exec::consts::SVD_URL_HOST;

use crate::plan::consts::TAG_AGGREF;
use crate::plan::consts::TAG_CONST;
use crate::plan::consts::TAG_LIST;
use crate::plan::consts::TAG_VAR;

use crate::plan::consts::F_AVG_FLOAT4;
use crate::plan::consts::F_AVG_FLOAT8;
use crate::plan::consts::F_SUM_FLOAT4_OID as F_SUM_FLOAT4;
use crate::plan::consts::F_SUM_FLOAT8_OID as F_SUM_FLOAT8;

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

pub fn pgexpr_exec(e: u64) -> Result<bool, SiftError> {
    expr_executable(e)
}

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
    out.restype = ast::list_int(ints.cast(), 0)? as u32;
    let ilen = pg_fields::length(ints.cast_const()) as i64;
    let nin = ((ilen - 1) / SIFT_AGG_PGX_INTS).max(0) as usize;
    out.nin = nin as c_int;
    for i in 0..nin {
        let p = 1 + SIFT_AGG_PGX_INTS * (i as i64);
        // SAFETY: zero-init `CSiftAggCol`.
        let mut c = CSiftAggCol::default();
        c.attno = ast::list_int(ints.cast(), p)? as c_int;
        c.typid = ast::list_int(ints.cast(), p + 1)? as u32;
        c.scale = ast::list_int(ints.cast(), p + 2)? as c_int;
        c.src = ast::list_int(ints.cast(), p + 3)? as u32;
        c.slot = ast::list_int(ints.cast(), p + 4)? as c_int;
        out.col[i] = c;
    }
    Ok(())
}

fn pgexpr_vec_type(s: &CSiftAggSpec, d: &CSiftAggDerive) -> Result<u32, SiftError> {
    // SAFETY: zero-init `CSiftAggPgItem`.
    let mut it: CSiftAggPgItem = unsafe { core::mem::zeroed() };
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
    // SAFETY: zero-init `CSiftAggPgItem`.
    let mut it: CSiftAggPgItem = unsafe { core::mem::zeroed() };
    pgexpr_item_at(s, d.aux as c_int, &mut it)?;
    Ok(it.nin == 0)
}

fn pgexpr_reset_cache(x: *mut CSiftAggPgExpr) -> Result<(), SiftError> {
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
    let old = crate::plan::host::pg::switch(cx);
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
    let _ = crate::plan::host::pg::switch(old);
    Ok(())
}

fn pgexpr_open(
    cx: *mut sift_abi::PgNode,
    ps: u64,
    e: *mut PgNode,
    nin: c_int,
    pin: *const CSiftAggPgIn,
) -> Result<*mut sift_abi::PgNode, SiftError> {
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
        let _ = pgexpr_open_pg(cx, ps as usize as *mut sift_abi::PgNode, e, xr)?;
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
            && expr_cache_ok(ps, e.expose_provenance() as u64)?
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
        Ok(xp)
    }
}

fn pgexpr_of(
    cx: u64,
    s: &CSiftAggSpec,
    d: &CSiftAggDerive,
    it: &CSiftAggPgItem,
    pin: *const CSiftAggPgIn,
) -> Result<u64, SiftError> {
    if !s.exec.is_null() {
        let cached = executor::aggregate_item(s.exec.cast(), (d.aux) as u64);
        if cached != 0 {
            return Ok(cached);
        }
    }
    let xp = pgexpr_open(
        cx as usize as *mut sift_abi::PgNode,
        0,
        (it.expr).cast(),
        it.nin,
        pin,
    )?;
    // SAFETY: `xp` is a valid `CSiftAggPgExpr`.
    unsafe { (*xp.cast::<CSiftAggPgExpr>()).restype = it.restype };
    Ok((xp) as usize as u64)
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
    let ewn = pg_fields::length(ew.cast_const()) as i64;
    for i in 0..ewn {
        let step = pg_fields::nth(ew.cast_const(), i);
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

fn spec_expr_serial_why(root: u64, s: &CSiftAggSpec) -> Result<*mut sift_abi::PgNode, SiftError> {
    let pgl = (s.pgexpr).cast::<PgList>();
    let npg = pg_fields::length(pgl.cast_const()) as i64;
    for i in 0..npg {
        let item = pg_fields::nth(pgl.cast_const(), i).cast::<PgList>();
        if leader_only(root, pg_fields::nth(item.cast_const(), 0))? {
            return Ok(WHY_EXPR_UNSAFE.as_ptr().cast_mut().cast());
        }
    }
    let mut route = s.route;
    while !route.is_null() {
        let out = ast::aggscoperoute_next_fields(route.cast())?;
        if leader_only(root, out.1)? {
            return Ok(WHY_COND_UNSAFE.as_ptr().cast_mut().cast());
        }
        route = out.0.cast();
    }
    if leader_only(root, s.vqual.cast())?
        || leader_only(root, s.filter.cast())?
        || leader_only(root, s.prune_array.cast())?
    {
        return Ok(WHY_COND_UNSAFE.as_ptr().cast_mut().cast());
    }
    if !s.ext.is_null() {
        // SAFETY: `s.ext` is valid when non-null.
        let ext = unsafe { &*s.ext };
        if !ext.test_inits.is_null()
            || leader_only(root, ext_exprs(ext)? as usize as *mut sift_abi::PgNode)?
        {
            return Ok(WHY_COND_UNSAFE.as_ptr().cast_mut().cast());
        }
    }
    let ps_io = ast::parallel_safe(root as usize as *mut sift_abi::PgNode, s.indexqual.cast())?;
    if ps_io == 0 {
        return Ok(WHY_COND_UNSAFE.as_ptr().cast_mut().cast());
    }
    if leader_only(root, s.topk_count.cast())? || leader_only(root, s.skip.cast())? {
        return Ok(WHY_LIMIT_UNSAFE.as_ptr().cast_mut().cast());
    }
    Ok(ptr::null_mut())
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
                let nv = pg_fields::length(ctx.vars.cast_const()) as i64;
                for k in 0..nv {
                    let w = pg_fields::nth(ctx.vars.cast_const(), k).cast::<PgNode>();
                    let wp = pg_fields::var_info(w.cast_const());
                    if (wp & 0xffff) as u32 == vno && ((wp >> 16) & 0xffff) as i16 == vatt {
                        return Ok(Some(
                            (ast::copy(x as usize as *mut sift_abi::PgNode, k + 1)?) as usize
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

pub fn pgexpr_exec_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = u64::from(pgexpr_exec(r.subject)?);
    Ok(())
}
pub fn case_count_pred_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let (pred, res) = expr_case_count_pred(r.subject, r.mode != 0)?.unwrap_or_default();
    r.out[0] = pred;
    r.out[1] = res;
    Ok(())
}
pub fn strip_zero_interval_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = expr_strip_zero_interval(r.subject)?;
    Ok(())
}
pub fn pgexpr_plan_ok_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = u64::from(expr_plan_ok(r.subject, r.input, r.mode != 0)?);
    Ok(())
}
pub fn pgexpr_vars_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let (vars, ok) = expr_collect_vars(r.subject, r.input as u32, r.context as u32)?;
    r.out[0] = u64::from(ok);
    r.out[1] = vars;
    Ok(())
}
pub fn pgexpr_derive_of_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let (root, rs, relid, e, d_ptr, items_ptr) = (
            r.subject,
            r.input as usize as *mut sift_abi::PgNode,
            r.context,
            r.target as usize as *mut sift_abi::PgNode,
            r.data as usize as *mut sift_abi::PgNode,
            r.callback as usize as *mut sift_abi::PgNode,
        );
        let needs_col = r.mode != 0;
        let elem_relid = ast::aggresolver_elem_relid(rs)?;
        if pg_fields::tag(e.cast_const()) == TAG_VAR
            || !expr_plan_ok(root, e.expose_provenance() as u64, false)?
        {
            r.out[0] = 0;
            return Ok(());
        }
        let (vars, vok) = expr_collect_vars(
            e.expose_provenance() as u64,
            relid as u32,
            elem_relid as u32,
        )?;
        if !vok || (vars == 0 && needs_col) {
            r.out[0] = 0;
            return Ok(());
        }
        let rt = native_ast::base_type((native_ast::expr_type(e.cast_const())?) as u32)? as u32;
        r.out[1] = u64::from(rt);
        let mut ints = ast::int_list(u64::from(rt))?;
        let nvars = pg_fields::length(vars as *const _) as i64;
        let d = &mut *d_ptr.cast::<CSiftAggDerive>();
        for i in 0..nvars {
            let v = pg_fields::nth(vars as *const _, i);
            let mut col = CSiftAggCol::default();
            let res = ast::ast_u2p(rs, v, (&mut col as *mut CSiftAggCol).cast())?;
            if res.0 == 0 {
                r.out[0] = 0;
                return Ok(());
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
            e.cast(),
            relid,
            elem_relid,
            vars as usize as *mut sift_abi::PgNode,
        )?;
        let item = ast::list2(renum, ints)?.cast::<PgNode>();
        let items = *items_ptr.cast::<*mut sift_abi::PgList>();
        let nitems = pg_fields::length(items.cast_const()) as i64;
        let mut at = 0i64;
        while at < nitems {
            let seen = pg_fields::nth(items.cast_const(), at).cast::<PgNode>();
            if native_ast::equal(seen.cast_const(), item.cast_const())? != 0 {
                break;
            }
            at += 1;
        }
        if at == nitems {
            let new_items = ast::append(items.cast(), item.cast())?;
            *items_ptr.cast::<u64>() = new_items as usize as u64;
        }
        d.kind = SVD_PG_EXPR;
        d.aux = at;
        r.out[0] = 1;
    }
    Ok(())
}
pub fn pgexpr_item_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let (s, out) = (
            &*(r.subject as usize as *const CSiftAggSpec),
            &mut *(r.input as usize as *mut CSiftAggPgItem),
        );
        pgexpr_item_at(s, r.mode as c_int, out)?;
    }
    Ok(())
}
unsafe fn derive_args<'a>(r: &S1Io) -> (&'a CSiftAggSpec, &'a CSiftAggDerive) {
    unsafe {
        (
            &*(r.subject as usize as *const CSiftAggSpec),
            &*(r.input as usize as *const CSiftAggDerive),
        )
    }
}
pub fn pgexpr_vec_type_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let (spec, derive) = unsafe { derive_args(r) };
    r.out[0] = u64::from(pgexpr_vec_type(spec, derive)?);
    Ok(())
}
pub fn pgexpr_sourceless_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let (spec, derive) = unsafe { derive_args(r) };
    r.out[0] = u64::from(pgexpr_sourceless(spec, derive)?);
    Ok(())
}
pub fn derive_vec_type_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let (spec, derive) = unsafe { derive_args(r) };
    r.out[0] = u64::from(match derive.kind {
        SVD_PG_EXPR => pgexpr_vec_type(spec, derive)?,
        SVD_URL_HOST | SVD_CASE_STR => SVEC_STRVIEW,
        _ => SVEC_I64,
    });
    Ok(())
}
pub fn spec_pg_inputs_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let s = &*(r.subject as usize as *const CSiftAggSpec);
        let mut n = 0i64;
        for k in 0..(s.nderive.max(0) as usize) {
            if s.derive[k].kind == SVD_PG_EXPR {
                let mut it: CSiftAggPgItem = core::mem::zeroed();
                pgexpr_item_at(s, s.derive[k].aux as c_int, &mut it)?;
                n += i64::from(it.nin);
            }
        }
        r.out[0] = n as u64;
    }
    Ok(())
}
pub fn spec_serial_why_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let root = r.subject;
        let s = &*(r.input as usize as *const CSiftAggSpec);
        if s.constant_groups {
            r.out[0] = (WHY_CONST_GROUP.as_ptr().cast_mut().cast::<c_void>()) as usize as u64;
            return Ok(());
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
                let kptr = s.key.add(i).cast::<c_void>();
                if ast::key_generic(r.input as usize as *mut sift_abi::PgNode, kptr.cast())? != 0 {
                    r.out[0] =
                        (WHY_GENERIC_DIST.as_ptr().cast_mut().cast::<c_void>()) as usize as u64;
                    return Ok(());
                }
            }
        }
        r.out[0] = (spec_expr_serial_why(root, s)?) as usize as u64;
    }
    Ok(())
}
pub fn spec_expr_serial_why_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let s = &*(r.input as usize as *const CSiftAggSpec);
        r.out[0] = (spec_expr_serial_why(r.subject, s)?) as usize as u64;
    }
    Ok(())
}
pub fn pgexpr_reset_cache_entry(r: &mut S1Io) -> Result<(), SiftError> {
    pgexpr_reset_cache(r.subject as usize as *mut CSiftAggPgExpr)?;
    Ok(())
}
pub fn pgexpr_open_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = (pgexpr_open(
        r.subject as usize as *mut sift_abi::PgNode,
        r.input,
        r.context as usize as *mut PgNode,
        r.mode as c_int,
        r.target as usize as *const CSiftAggPgIn,
    )?) as usize as u64;
    Ok(())
}
pub fn pgexpr_eval_one_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let x = r.subject as usize as *mut CSiftAggPgExpr;
        let row = r.mode as u16;
        let (res, isnull) = crate::hooks::eval_one_row_pub(
            &mut *x,
            r.input as usize as *const *const CSiftVec,
            row,
            ((*x).result_cx) as usize as u64,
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
fn word<T>(r: &S1Io, i: usize) -> *mut T {
    let v = match i {
        0 => r.subject,
        1 => r.input,
        2 => r.context,
        3 => r.target,
        4 => r.data,
        5 => r.callback,
        _ => 0,
    };
    ptr::with_exposed_provenance_mut(v as usize)
}
pub fn pgexpr_evaluate_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let x = word(r, 0);
    unsafe { expr_evaluate(x, word(r, 1), word(r, 2), derived_vector_type(x)?) }
}
pub fn pgexpr_derive_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let x = word(r, 0);
    unsafe {
        expr_derive(
            x,
            word(r, 1),
            word(r, 2),
            word(r, 3),
            derived_vector_type(x)?,
        )
    }
}
pub fn pgexpr_derive_row_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let x = word(r, 0);
    unsafe {
        let all_valid = &mut *word::<bool>(r, 3);
        expr_derive_row(
            x,
            word(r, 1),
            r.mode as u16,
            word(r, 2),
            all_valid,
            derived_vector_type(x)?,
        )
    }
}
pub fn pgexpr_derive_end_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let x = &*(r.subject as usize as *const CSiftAggPgExpr);
        let rvt = if x.res_native {
            ast::type_native(u64::from(x.restype))?.1 as u32
        } else {
            SVEC_DATUM
        };

        sift_rs_pgexpr_derive_end(SiftRsPgexprDeriveEndArgs {
            native: x.res_native,
            restype: x.restype,
            res_vec_type: rvt,
            res_typlen: x.res_typlen,
            res_typbyval: x.res_typbyval,
            bs: r.input as usize as *const CSiftBatchSel,
            all_valid: r.mode != 0,
            out: r.context as usize as *mut CSiftVxOut,
        });
    }
    Ok(())
}
pub fn pgexpr_derive_begin_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let _ = crate::plan::host::pg::ast_check_stack()?;
        let (x, out) = (
            &mut *(r.subject as usize as *mut CSiftAggPgExpr),
            &mut *(r.input as usize as *mut CSiftVxOut),
        );
        let _ = pgexpr_resolve(x)?;
        if !x.result_cx.is_null() {
            let _ = crate::plan::host::pg::reset_context((x.result_cx).cast())?;
        }
        out.valid.fill(0);
    }
    Ok(())
}
pub fn pgexpr_bind_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let (cx, col_fn, arg) = (
            r.subject,
            r.target as usize as *mut sift_abi::PgNode,
            r.data as usize as *mut sift_abi::PgNode,
        );
        let in_out = r.callback as usize as *mut *const CSiftVec;
        let (s, d) = (
            &*(r.input as usize as *const CSiftAggSpec),
            &*(r.context as usize as *const CSiftAggDerive),
        );
        let mut it: CSiftAggPgItem = core::mem::zeroed();
        pgexpr_item_at(s, d.aux as c_int, &mut it)?;
        let mut pin = [CSiftAggPgIn { typid: 0, scale: 0 }; MAX_COLS];
        for i in 0..(it.nin.max(0) as usize) {
            let c = &it.col[i];
            let vec_ptr = executor::bind_input_column(
                col_fn,
                arg,
                c.attno as u32 as u64,
                u64::from(c.typid),
                i64::from(c.scale),
            )?;
            {
                *in_out.add(i) = vec_ptr.cast()
            };
            pin[i] = CSiftAggPgIn {
                typid: c.typid,
                scale: c.scale,
            };
        }
        r.out[0] = pgexpr_of(cx, s, d, &it, pin.as_ptr())?;
    }
    Ok(())
}
pub fn pgexpr_of_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let (s, d, it) = (
            &*(r.input as usize as *const CSiftAggSpec),
            &*(r.context as usize as *const CSiftAggDerive),
            &*(r.target as usize as *const CSiftAggPgItem),
        );
        r.out[0] = pgexpr_of(r.subject, s, d, it, r.data as usize as *const CSiftAggPgIn)?;
    }
    Ok(())
}
pub fn has_float_sum_avg_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        if sift_rs_has_float_sum_avg_native((r.subject as usize as *const sift_abi::PgNode).cast())
        {
            r.out[0] = 1;
            return Ok(());
        }
        let s = &*(r.subject as usize as *const CSiftAggSpec);
        let list = if !s.gen_written.is_null() {
            (s.gen_written).cast::<PgList>()
        } else {
            (s.genref).cast::<PgList>()
        };
        let n = pg_fields::length(list.cast_const()) as i64;
        for i in 0..n {
            let a = pg_fields::nth(list.cast_const(), i).cast::<PgNode>();
            let fnoid = pg_fields::agg_info(a.cast_const()) as u32;
            if matches!(
                fnoid,
                F_SUM_FLOAT4 | F_SUM_FLOAT8 | F_AVG_FLOAT4 | F_AVG_FLOAT8
            ) {
                r.out[0] = 1;
                return Ok(());
            }
        }
        r.out[0] = 0;
    }
    Ok(())
}
pub fn sift_vn_derive_of_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let max_fac = ast::store_settings()? as usize;
        let Some((facs, cols, scale)) = expr_num_derive(r.subject, r.input, max_fac)? else {
            r.out[0] = 0;
            return Ok(());
        };
        let d = &mut *(r.context as usize as *mut CSiftAggDerive);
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
        r.out[0] = 1;
    }
    Ok(())
}
pub fn sift_vn_derive_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        host_result!(sift_rs_vn_derive(
            r.subject as usize as *const CSiftAggDerive,
            r.input as usize as *const *mut CSiftVec,
            r.context as usize as *const CSiftVec,
            r.mode as c_int,
            r.target as usize as *const CSiftBatchSel,
            r.data as usize as *mut CSiftVxOut
        ))?;
    }
    Ok(())
}
pub fn sift_vn_filter_to_case_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let a = r.subject;
    r.out[0] = if a == 0 || pg_fields::agg_filter(a as *const _).is_null() {
        0
    } else {
        expr_filter_to_case(a)?
    };
    Ok(())
}
pub fn sift_vn_bind_agg_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let a = r.subject;
    r.out[0] = if aggref_is_plain_var_or_star(a as usize as *mut PgNode)? {
        0
    } else {
        expr_bind_aggregate(a, r.mode != 0)?
    };
    Ok(())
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
    let n = pg_fields::length(tlist.cast_const()) as i64;
    let mut out_nodes = Vec::with_capacity(n.max(0) as usize);
    for i in 0..n {
        let te = pg_fields::nth(tlist.cast_const(), i).cast::<PgNode>();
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
    let n = pg_fields::length(exprs.cast_const()) as i64;
    let mut out_nodes = Vec::with_capacity(n.max(0) as usize);
    for i in 0..n {
        let e = pg_fields::nth(exprs.cast_const(), i);
        let sgref = ast::pathtarget_exprs_fields(target, i)?;
        out_nodes.push(if sgref != 0 {
            e
        } else {
            vn_rewrite_aggs(e.cast(), rewrite)?
        });
    }
    pg_list_from_ptrs(&out_nodes)
}
pub fn sift_vn_rewrite_aggs_opts_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = (vn_rewrite_aggs_opts_impl(r.subject as usize as *mut PgNode, r.mode != 0)?) as usize as u64;
    Ok(())
}
pub fn sift_vn_rewrite_tlist_opts_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = (vn_rewrite_tlist_opts_impl(r.subject as usize as *mut PgList, r.mode != 0)?) as usize as u64;
    Ok(())
}
pub fn sift_vn_rewrite_target_opts_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = (vn_rewrite_target_opts_impl(r.subject as usize as *mut sift_abi::PgNode, r.mode != 0)?) as usize as u64;
    Ok(())
}
