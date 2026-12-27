//! Full Rust implementation of `src/agg/expr/{pg,num}.h`, replacing
//! `agg_plan_expr_eval.c` (676 LOC) and `agg_plan_expr_num.c` (387 LOC).

use crate::hooks::pg_fields;
use core::ffi::{CStr, c_int};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::host_result;
use sift_pg_core::sys::crt::host_cb as native_ast;

use sift_abi::pg::{
    BPCHAROID, DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
    VARCHAROID,
};
use sift_agg_vexpr::VAL_CACHE_INIT_CAP;
use sift_host::SiftError;

use crate::hooks::expr_eval_dispatch;
use crate::hooks::expr_plan_run;
use crate::hooks::pg_node_list;
use crate::hooks::{expr_num_derive, expr_num_rewrite};
use sift_abi::agg::{SVEC_DATUM, SVEC_I64, SVEC_STRVIEW};
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec};
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftAggDerive, CSiftVxOut};
use sift_pg_agg_abi::crt_expr_eval::{CSiftAggPgExpr, MAX_COLS};
use sift_pg_agg_abi::f2_agg_two_core::CSiftAggPgIn;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};

use crate::plan::expr::coalesce::{
    sift_rs_has_float_sum_avg_native, sift_rs_pgexpr_derive_end, sift_rs_val_cache_init_fields,
};
use crate::plan::expr::numeric::sift_rs_vn_derive;
use crate::plan::s1::host::{S1Io, pg_list_op, s1_ast_6, s1_ast_q, s1_exec_6, s1_exec_q};
use sift_pg_agg_abi::expr_coalesce::{CSiftValCache, CSiftValSlot};

use crate::plan::consts::SIFT_AGG_PGX_RELID_WORD as SIFT_AGG_PGX_RELID;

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
    // SAFETY: `pgx` is unused for mode 1.
    Ok(unsafe { expr_plan_run(1, e, 0, 0, false, ptr::null_mut()) }?.2)
}

fn leader_only(root: u64, node: u64) -> Result<bool, SiftError> {
    if node == 0 {
        return Ok(false);
    }
    // SAFETY: `pgx` is unused for mode 6.
    Ok(unsafe { expr_plan_run(6, root, node, 0, false, ptr::null_mut()) }?.2)
}

pub fn pgexpr_resolve(x: &mut CSiftAggPgExpr) -> Result<u32, SiftError> {
    let info = s1_ast_q(21, u64::from(x.restype), 0, 0, 0, 0)?;
    if x.res_of != x.restype {
        x.res_of = x.restype;
        x.res_native = info[0] != 0;
        x.res_typlen = 0;
        x.res_typbyval = false;
        if !x.res_native {
            let tb = s1_ast_q(21, u64::from(x.restype), 0, 0, 0, 1)?[0];
            x.res_typlen = (tb & 0xffff) as u16 as i16;
            x.res_typbyval = ((tb >> 16) & 1) != 0;
        }
    }
    Ok(if x.res_native {
        info[1] as u32
    } else {
        SVEC_DATUM
    })
}

fn pgexpr_item_at(s: &CSiftAggSpec, at: c_int, out: &mut CSiftAggPgItem) -> Result<(), SiftError> {
    let item = pg_fields::nth(s.pgexpr as *const _, i64::from(at));
    out.expr = pg_fields::nth(item as *const _, 0) as *mut core::ffi::c_void;
    let ints = pg_fields::nth(item as *const _, 1);
    out.restype = s1_ast_q(2, ints, 0, 0, 0, 0)?[0] as u32;
    let ilen = pg_fields::length(ints as *const _) as i64;
    let nin = ((ilen - 1) / SIFT_AGG_PGX_INTS).max(0) as usize;
    out.nin = nin as c_int;
    for i in 0..nin {
        let p = 1 + SIFT_AGG_PGX_INTS * (i as i64);
        // SAFETY: zero-init `CSiftAggCol`.
        let mut c = CSiftAggCol::default();
        c.attno = s1_ast_q(2, ints, 0, 0, 0, p)?[0] as c_int;
        c.typid = s1_ast_q(2, ints, 0, 0, 0, p + 1)?[0] as u32;
        c.scale = s1_ast_q(2, ints, 0, 0, 0, p + 2)?[0] as c_int;
        c.src = s1_ast_q(2, ints, 0, 0, 0, p + 3)?[0] as u32;
        c.slot = s1_ast_q(2, ints, 0, 0, 0, p + 4)?[0] as c_int;
        out.col[i] = c;
    }
    Ok(())
}

fn pgexpr_vec_type(s: &CSiftAggSpec, d: &CSiftAggDerive) -> Result<u32, SiftError> {
    // SAFETY: zero-init `CSiftAggPgItem`.
    let mut it: CSiftAggPgItem = unsafe { core::mem::zeroed() };
    pgexpr_item_at(s, d.aux as c_int, &mut it)?;
    let info = s1_ast_q(21, u64::from(it.restype), 0, 0, 0, 0)?;
    Ok(if info[0] != 0 {
        info[1] as u32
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
        let (ccx, is_text) = ((*vc).cache_cx as usize as u64, (*vc).is_text);
        let _ = s1_exec_q(1, ccx, 0, 0, 0, 2)?;
        let slots_bytes = (VAL_CACHE_INIT_CAP * size_of::<CSiftValSlot>()) as u64;
        let slots = s1_exec_q(1, ccx, slots_bytes, 0, 0, 1)?[0] as usize as *mut CSiftValSlot;
        sift_rs_val_cache_init_fields(&mut *vc, slots, is_text);
        Ok(())
    }
}

fn pgexpr_open_pg(cx: u64, ps: u64, e: u64, xr: &mut CSiftAggPgExpr) -> Result<(), SiftError> {
    let old = s1_exec_q(1, cx, 0, 0, 0, 7)?[0];
    let n = xr.nin.max(1) as u64;
    let desc = s1_exec_q(2, n, 0, 0, 0, 0)?[0];
    if xr.nin == 0 {
        let _ = s1_exec_6(2, [desc, 1, 0, u64::from(INT4OID), 0, 0], 1, -1)?;
    } else {
        for i in 0..(xr.nin as usize) {
            let _ = s1_exec_6(
                2,
                [desc, (i + 1) as u64, 0, u64::from(xr.inputs[i].typid), 0, 0],
                1,
                -1,
            )?;
        }
    }
    let _ = s1_exec_q(2, desc, 0, 0, 0, 3)?;
    let slot = s1_exec_q(2, desc, 0, 0, 0, 4)?[0];
    let ec = s1_exec_q(3, ps, 0, 0, 0, 0)?[0];
    let _ = s1_exec_q(3, ec, slot, 1, 0, 11)?;
    let state = s1_exec_q(3, e, ps, 0, 0, 4)?[0];
    let ety = native_ast::expr_type(e as *const _)?;
    let tb = s1_ast_q(21, ety, 0, 0, 0, 1)?[0];
    xr.slot = slot as usize as *mut core::ffi::c_void;
    xr.econtext = ec as usize as *mut sift_abi::PgExprContext;
    xr.state = state as usize as *mut core::ffi::c_void;
    xr.eval_typlen = (tb & 0xffff) as u16 as i16;
    xr.eval_byval = ((tb >> 16) & 1) != 0;
    if !xr.eval_byval {
        let rcx = s1_exec_q(
            1,
            cx,
            c"sift expression results".as_ptr() as usize as u64,
            0,
            0,
            4,
        )?[0];
        xr.result_cx = rcx as usize as *mut sift_abi::HostMemCtx;
    }
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    Ok(())
}

fn pgexpr_open(
    cx: u64,
    ps: u64,
    e: u64,
    nin: c_int,
    pin: *const CSiftAggPgIn,
) -> Result<u64, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let xp = s1_exec_q(1, cx, size_of::<CSiftAggPgExpr>() as u64, 0, 0, 1)?[0];
        let x = xp as usize as *mut CSiftAggPgExpr;
        let xr = &mut *x;
        xr.cx = cx as usize as *mut core::ffi::c_void;
        xr.nin = nin;
        let n = (nin.max(0) as usize).min(MAX_COLS);
        for i in 0..n {
            let mut p = *pin.add(i);
            p.typid = native_ast::base_type(u32::from(p.typid))? as u32;
            xr.inputs[i] = p;
        }
        let _ = pgexpr_open_pg(cx, ps, e, xr)?;
        let _ = expr_plan_run(7, e, 0, 0, false, x)?;
        if nin == 1 && matches!(xr.inputs[0].typid, TIMESTAMPOID | TIMESTAMPTZOID) {
            let _ = s1_exec_6(
                5,
                [cx, e, (&mut xr.step as *mut _) as usize as u64, 0, 0, 0],
                6,
                0,
            )?;
        } else if nin == 1
            && !xr.coal.active
            && !(native_ast::volatile(e as *const _)? != 0)
            && matches!(
                xr.inputs[0].typid,
                DATEOID | INT2OID | INT4OID | INT8OID | TEXTOID | VARCHAROID | BPCHAROID
            )
            && expr_plan_run(8, ps, e, 0, false, ptr::null_mut())?.2
        {
            let vc_ptr = s1_exec_q(1, cx, size_of::<CSiftValCache>() as u64, 0, 0, 1)?[0] as usize
                as *mut CSiftValCache;
            let ccx = s1_exec_q(1, cx, c"sift expr cache".as_ptr() as usize as u64, 0, 0, 4)?[0];
            let slots_bytes = (VAL_CACHE_INIT_CAP * size_of::<CSiftValSlot>()) as u64;
            let slots = s1_exec_q(1, ccx, slots_bytes, 0, 0, 1)?[0] as usize as *mut CSiftValSlot;
            let is_text = matches!(xr.inputs[0].typid, TEXTOID | VARCHAROID | BPCHAROID);

            (*vc_ptr).cache_cx = ccx as usize as *mut sift_abi::HostMemCtx;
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
        let cached = s1_exec_6(5, [s.exec as usize as u64, 0, 0, 0, 0, 0], 15, d.aux)?[0];
        if cached != 0 {
            return Ok(cached);
        }
    }
    let xp = pgexpr_open(cx, 0, it.expr as u64, it.nin, pin)?;
    // SAFETY: `xp` is a valid `CSiftAggPgExpr`.
    unsafe { (*(xp as usize as *mut CSiftAggPgExpr)).restype = it.restype };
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
        nodes.push(p as usize as u64);
    }
    let ew = x.elem_where as usize as u64;
    let ewn = pg_fields::length(ew as *const _) as i64;
    for i in 0..ewn {
        let step = pg_fields::nth(ew as *const _, i);
        let item = if pg_fields::tag(step as *const _) == TAG_LIST {
            pg_fields::nth(step as *const _, 0)
        } else {
            step
        };
        nodes.push(item);
    }
    for d in 0..(x.ndims.max(0) as usize).min(x.on.len()) {
        nodes.push(x.on[d] as usize as u64);
    }
    pg_node_list(&nodes, false)
}

fn spec_expr_serial_why(root: u64, s: &CSiftAggSpec) -> Result<u64, SiftError> {
    let pgl = s.pgexpr as usize as u64;
    let npg = pg_fields::length(pgl as *const _) as i64;
    for i in 0..npg {
        let item = pg_fields::nth(pgl as *const _, i);
        if leader_only(root, pg_fields::nth(item as *const _, 0))? {
            return Ok(WHY_EXPR_UNSAFE.as_ptr() as usize as u64);
        }
    }
    let mut route = s.route as usize as u64;
    while route != 0 {
        let out = s1_ast_q(21, route, 0, 0, 0, 9)?;
        if leader_only(root, out[1])? {
            return Ok(WHY_COND_UNSAFE.as_ptr() as usize as u64);
        }
        route = out[0];
    }
    if leader_only(root, s.vqual as usize as u64)?
        || leader_only(root, s.filter as usize as u64)?
        || leader_only(root, s.prune_array as usize as u64)?
    {
        return Ok(WHY_COND_UNSAFE.as_ptr() as usize as u64);
    }
    if !s.ext.is_null() {
        // SAFETY: `s.ext` is valid when non-null.
        let ext = unsafe { &*s.ext };
        if !ext.test_inits.is_null() || leader_only(root, ext_exprs(ext)?)? {
            return Ok(WHY_COND_UNSAFE.as_ptr() as usize as u64);
        }
    }
    let ps_io = s1_ast_6(16, [root, s.indexqual as usize as u64, 0, 0, 0, 0], 8, 0)?;
    if ps_io[0] == 0 {
        return Ok(WHY_COND_UNSAFE.as_ptr() as usize as u64);
    }
    if leader_only(root, s.topk_count as usize as u64)?
        || leader_only(root, s.skip as usize as u64)?
    {
        return Ok(WHY_LIMIT_UNSAFE.as_ptr() as usize as u64);
    }
    Ok(0)
}

fn aggref_is_plain_var_or_star(a: u64) -> Result<bool, SiftError> {
    if a == 0 {
        return Ok(true);
    }
    if pg_fields::agg_filter(a as *const _) != 0 {
        return Ok(false);
    }
    let args = pg_fields::agg_args(a as *const _);
    if args == 0 {
        return Ok(true);
    }
    if pg_fields::length(args as *const _) == 1 {
        let te = pg_fields::nth(args as *const _, 0);
        let expr = pg_fields::target_expr(te as *const _);
        return Ok(pg_fields::tag(expr as *const _) == TAG_VAR);
    }
    Ok(false)
}

struct RenumCtx {
    relid: u32,
    elem_relid: u32,
    vars: u64,
}

pub fn pgexpr_renumber(e: u64, relid: u64, elem_relid: u64, vars: u64) -> Result<u64, SiftError> {
    if e == 0 {
        return Ok(0);
    }
    let ctx = RenumCtx {
        relid: relid as u32,
        elem_relid: elem_relid as u32,
        vars,
    };
    renum_step(e, &ctx)
}

fn renum_step(n: u64, ctx: &RenumCtx) -> Result<u64, SiftError> {
    crate::plan::cte::tree::mutate_expr(n, &mut |x| {
        if pg_fields::tag(x as *const _) == TAG_VAR {
            let vp = pg_fields::var_info(x as *const _);
            let vno = (vp & 0xffff) as u32;
            let vatt = ((vp >> 16) & 0xffff) as i16;
            if vno == ctx.relid || (ctx.elem_relid != 0 && vno == ctx.elem_relid) {
                let nv = pg_fields::length(ctx.vars as *const _) as i64;
                for k in 0..nv {
                    let w = pg_fields::nth(ctx.vars as *const _, k);
                    let wp = pg_fields::var_info(w as *const _);
                    if (wp & 0xffff) as u32 == vno && ((wp >> 16) & 0xffff) as i16 == vatt {
                        return Ok(Some(s1_ast_q(19, x, SIFT_AGG_PGX_RELID, 0, 0, k + 1)?[0]));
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

fn num_mut_step(n: u64, mode: i64) -> Result<u64, SiftError> {
    crate::plan::cte::tree::mutate_expr(n, &mut |x| {
        if pg_fields::tag(x as *const _) == TAG_AGGREF {
            let r = if aggref_is_plain_var_or_star(x)? {
                native_ast::copy(x as *const _)?
            } else {
                expr_num_rewrite(mode as c_int, x, false)?
            };
            if r != 0 {
                return Ok(Some(r));
            }
        }
        Ok(None)
    })
}

fn vn_rewrite_aggs(expr: u64, rewrite: bool) -> Result<u64, SiftError> {
    if !rewrite || expr == 0 {
        return Ok(expr);
    }
    let tag = pg_fields::tag(expr as *const _);
    if tag == TAG_VAR
        || tag == TAG_CONST
        || (tag == TAG_AGGREF && aggref_is_plain_var_or_star(expr)?)
    {
        return Ok(expr);
    }
    let m3 = num_mut_step(expr, 3)?;
    let m4 = num_mut_step(m3, 4)?;
    Ok(s1_ast_q(21, m4, 0, 0, 0, 4)?[0])
}

pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        match entry {
            // 20: sift_agg_pgexpr_exec(e)
            20 => {
                r.out[0] = u64::from(pgexpr_exec(r.a[0])?);
            }
            // 21: sift_agg_case_count_pred(e, sum, res_out)
            21 => {
                let (pred, res, _) = expr_plan_run(2, r.a[0], 0, 0, r.i[0] != 0, ptr::null_mut())?;
                r.out[0] = pred;
                r.out[1] = res;
            }
            // 22: sift_agg_strip_zero_interval(e)
            22 => {
                r.out[0] = expr_plan_run(3, r.a[0], 0, 0, false, ptr::null_mut())?.0;
            }
            // 23: sift_agg_pgexpr_plan_ok[_bound](root, e, bound)
            23 => {
                r.out[0] =
                    u64::from(expr_plan_run(4, r.a[0], r.a[1], 0, r.i[0] != 0, ptr::null_mut())?.2);
            }
            // 24: sift_agg_pgexpr_vars(e, relid, elem_relid) -> out[0]=ok, out[1]=vars
            24 => {
                let (vl, _, ok) = expr_plan_run(5, r.a[0], r.a[1], r.a[2], false, ptr::null_mut())?;
                r.out[0] = u64::from(ok);
                r.out[1] = vl;
            }
            // 25: sift_agg_pgexpr_renumber(e, relid, elem_relid, vars)
            25 => {
                r.out[0] = pgexpr_renumber(r.a[0], r.a[1], r.a[2], r.a[3])?;
            }
            // 26: sift_agg_pgexpr_derive_of(root, rs, relid, e, needs_column, d, restype_out, items_io)
            26 => {
                let (root, rs, relid, e, d_ptr, items_ptr) =
                    (r.a[0], r.a[1], r.a[2], r.a[3], r.a[4], r.a[5]);
                let needs_col = r.i[0] != 0;
                let elem_relid = s1_ast_q(20, rs, 0, 0, 0, 0)?[0];
                if pg_fields::tag(e as *const _) == TAG_VAR
                    || !expr_plan_run(4, root, e, 0, false, ptr::null_mut())?.2
                {
                    r.out[0] = 0;
                    return Ok(());
                }
                let (vars, _, vok) =
                    expr_plan_run(5, e, relid, elem_relid, false, ptr::null_mut())?;
                if !vok || (vars == 0 && needs_col) {
                    r.out[0] = 0;
                    return Ok(());
                }
                let rt =
                    native_ast::base_type((native_ast::expr_type(e as *const _)?) as u32)? as u32;
                r.out[1] = u64::from(rt);
                let mut ints = pg_list_op(0, [u64::from(rt), 0, 0, 0, 0, 0])?;
                let nvars = pg_fields::length(vars as *const _) as i64;
                let d = &mut *(d_ptr as usize as *mut CSiftAggDerive);
                for i in 0..nvars {
                    let v = pg_fields::nth(vars as *const _, i);
                    let mut col = CSiftAggCol::default();
                    let res = s1_ast_q(
                        20,
                        rs,
                        v,
                        (&mut col as *mut CSiftAggCol) as usize as u64,
                        0,
                        1,
                    )?;
                    if res[0] == 0 {
                        r.out[0] = 0;
                        return Ok(());
                    }
                    if i == 0 {
                        d.src = col;
                    }
                    ints = pg_list_op(
                        1,
                        [
                            ints,
                            res[1],
                            u64::from(col.typid),
                            col.scale as u32 as u64,
                            u64::from(col.src),
                            col.slot as u32 as u64,
                        ],
                    )?;
                }
                let renum = pgexpr_renumber(e, relid, elem_relid, vars)?;
                let item = pg_list_op(2, [renum, ints, 0, 0, 0, 0])?;
                let items = *(items_ptr as usize as *const u64);
                let nitems = pg_fields::length(items as *const _) as i64;
                let mut at = 0i64;
                while at < nitems {
                    let seen = pg_fields::nth(items as *const _, at);
                    if native_ast::equal(seen as *const _, item as *const _)? != 0 {
                        break;
                    }
                    at += 1;
                }
                if at == nitems {
                    let new_items = pg_list_op(3, [items, item, 0, 0, 0, 0])?;
                    *(items_ptr as usize as *mut u64) = new_items;
                }
                d.kind = SVD_PG_EXPR;
                d.aux = at;
                r.out[0] = 1;
            }
            // 27: sift_agg_pgexpr_item_at(s, at, out)
            27 => {
                let (s, out) = (
                    &*(r.a[0] as usize as *const CSiftAggSpec),
                    &mut *(r.a[1] as usize as *mut CSiftAggPgItem),
                );
                pgexpr_item_at(s, r.i[0] as c_int, out)?;
            }
            // 28: pgexpr_vec_type, 29: pgexpr_sourceless, 30: derive_vec_type
            28..=30 => {
                let (s, d) = (
                    &*(r.a[0] as usize as *const CSiftAggSpec),
                    &*(r.a[1] as usize as *const CSiftAggDerive),
                );
                r.out[0] = match entry {
                    28 => u64::from(pgexpr_vec_type(s, d)?),
                    29 => u64::from(pgexpr_sourceless(s, d)?),
                    _ => u64::from(if d.kind == SVD_PG_EXPR {
                        pgexpr_vec_type(s, d)?
                    } else if d.kind == SVD_URL_HOST || d.kind == SVD_CASE_STR {
                        SVEC_STRVIEW
                    } else {
                        SVEC_I64
                    }),
                };
            }
            // 31: sift_agg_spec_pg_inputs(s)
            31 => {
                let s = &*(r.a[0] as usize as *const CSiftAggSpec);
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
            // 32: sift_agg_spec_serial_why(root, s)
            32 => {
                let root = r.a[0];
                let s = &*(r.a[1] as usize as *const CSiftAggSpec);
                if s.constant_groups {
                    r.out[0] = WHY_CONST_GROUP.as_ptr() as usize as u64;
                    return Ok(());
                }
                let mut distinct = false;
                for j in 0..(s.naggs.max(0) as usize) {
                    let kind = (*s.agg.add(j)).kind;
                    if s1_ast_q(21, u64::from(kind), 0, 0, 0, 3)?[0] != 0 {
                        distinct = true;
                        break;
                    }
                }
                if distinct {
                    for i in 0..(s.nkeys.max(0) as usize) {
                        let kptr = s.key.add(i) as usize as u64;
                        if s1_ast_q(21, r.a[1], kptr, 0, 0, 2)?[0] != 0 {
                            r.out[0] = WHY_GENERIC_DIST.as_ptr() as usize as u64;
                            return Ok(());
                        }
                    }
                }
                r.out[0] = spec_expr_serial_why(root, s)?;
            }
            // 33: sift_agg_spec_expr_serial_why(root, s)
            33 => {
                let s = &*(r.a[1] as usize as *const CSiftAggSpec);
                r.out[0] = spec_expr_serial_why(r.a[0], s)?;
            }
            // 34: sift_agg_pgexpr_reset_cache(x)
            34 => pgexpr_reset_cache(r.a[0] as usize as *mut CSiftAggPgExpr)?,
            // 35: sift_agg_pgexpr_open(cx, ps, e, nin, pin)
            35 => {
                r.out[0] = pgexpr_open(
                    r.a[0],
                    r.a[1],
                    r.a[2],
                    r.i[0] as c_int,
                    r.a[3] as usize as *const CSiftAggPgIn,
                )?;
            }
            // 36: sift_agg_pgexpr_eval_one(x, in, r)
            36 => {
                let x = r.a[0] as usize as *mut CSiftAggPgExpr;
                let row = r.i[0] as u16;
                let (res, isnull) = crate::hooks::eval_one_row_pub(
                    &mut *x,
                    r.a[1] as usize as *const *const CSiftVec,
                    row,
                    (*x).result_cx as usize as u64,
                    false,
                )?;

                (*x).vals[usize::from(row)] = res as usize;
                (*x).isnull[usize::from(row)] = isnull;
            }
            // 37: sift_agg_pgexpr_eval / coal_derive / derive_row / derive (mode in i[0])
            37 => {
                let x = r.a[0] as usize as *mut CSiftAggPgExpr;
                let (res_native, restype) = ((*x).res_native, (*x).restype);
                let rvt = if res_native {
                    s1_ast_q(21, u64::from(restype), 0, 0, 0, 0)?[1] as u32
                } else {
                    SVEC_DATUM
                };

                expr_eval_dispatch(
                    r.i[0] as c_int,
                    x,
                    r.a[1] as usize as *const *const CSiftVec,
                    r.a[2] as usize as *const CSiftBatchSel,
                    r.a[3] as usize as *mut CSiftVxOut,
                    ptr::null(),
                    r.i[1] as u16,
                    r.a[4] as usize as *mut bool,
                    rvt,
                )?;
            }
            // 38: sift_agg_pgexpr_resolve(x)
            38 => {
                let _ = pgexpr_resolve(&mut *(r.a[0] as usize as *mut CSiftAggPgExpr))?;
            }
            // 39: sift_agg_pgexpr_derive_end(x, bs, all_valid, out)
            39 => {
                let x = &*(r.a[0] as usize as *const CSiftAggPgExpr);
                let rvt = if x.res_native {
                    s1_ast_q(21, u64::from(x.restype), 0, 0, 0, 0)?[1] as u32
                } else {
                    SVEC_DATUM
                };

                sift_rs_pgexpr_derive_end(
                    x.res_native,
                    x.restype,
                    rvt,
                    x.res_typlen,
                    x.res_typbyval,
                    r.a[1] as usize as *const CSiftBatchSel,
                    r.i[0] != 0,
                    r.a[2] as usize as *mut CSiftVxOut,
                );
            }
            // 40: sift_agg_pgexpr_derive_begin(x, out)
            40 => {
                let _ = s1_exec_q(1, 0, 0, 0, 0, 5)?;
                let (x, out) = (
                    &mut *(r.a[0] as usize as *mut CSiftAggPgExpr),
                    &mut *(r.a[1] as usize as *mut CSiftVxOut),
                );
                let _ = pgexpr_resolve(x)?;
                if !x.result_cx.is_null() {
                    let _ = s1_exec_q(1, x.result_cx as usize as u64, 0, 0, 0, 2)?;
                }
                out.valid.fill(0);
            }
            // 41: sift_agg_pgexpr_bind(cx, s, d, col_fn, arg, in_out)
            41 => {
                let (cx, col_fn, arg) = (r.a[0], r.a[3], r.a[4]);
                let in_out = r.a[5] as usize as *mut *const CSiftVec;
                let (s, d) = (
                    &*(r.a[1] as usize as *const CSiftAggSpec),
                    &*(r.a[2] as usize as *const CSiftAggDerive),
                );
                let mut it: CSiftAggPgItem = core::mem::zeroed();
                pgexpr_item_at(s, d.aux as c_int, &mut it)?;
                let mut pin = [CSiftAggPgIn { typid: 0, scale: 0 }; MAX_COLS];
                for i in 0..(it.nin.max(0) as usize) {
                    let c = &it.col[i];
                    let vec_ptr = s1_exec_6(
                        5,
                        [col_fn, arg, c.attno as u32 as u64, u64::from(c.typid), 0, 0],
                        14,
                        i64::from(c.scale),
                    )?[0];
                    {
                        *in_out.add(i) = vec_ptr as usize as *const CSiftVec
                    };
                    pin[i] = CSiftAggPgIn {
                        typid: c.typid,
                        scale: c.scale,
                    };
                }
                r.out[0] = pgexpr_of(cx, s, d, &it, pin.as_ptr())?;
            }
            // 42: sift_agg_pgexpr_of(cx, s, d, it, pin)
            42 => {
                let (s, d, it) = (
                    &*(r.a[1] as usize as *const CSiftAggSpec),
                    &*(r.a[2] as usize as *const CSiftAggDerive),
                    &*(r.a[3] as usize as *const CSiftAggPgItem),
                );
                r.out[0] = pgexpr_of(r.a[0], s, d, it, r.a[4] as usize as *const CSiftAggPgIn)?;
            }
            // 43: sift_agg_has_float_sum_avg(spec)
            43 => {
                if sift_rs_has_float_sum_avg_native(r.a[0] as usize as *const core::ffi::c_void) {
                    r.out[0] = 1;
                    return Ok(());
                }
                let s = &*(r.a[0] as usize as *const CSiftAggSpec);
                let list = if !s.gen_written.is_null() {
                    s.gen_written as usize as u64
                } else {
                    s.genref as usize as u64
                };
                let n = pg_fields::length(list as *const _) as i64;
                for i in 0..n {
                    let a = pg_fields::nth(list as *const _, i);
                    let fnoid = pg_fields::agg_info(a as *const _) as u32;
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
            // 44: sift_agg_ext_exprs(x)
            44 => {
                let x = &*(r.a[0] as usize as *const CSiftAggExt);
                r.out[0] = ext_exprs(x)?;
            }
            // 45: sift_vn_derive_of(rs, e, d)
            45 => {
                let max_fac = s1_ast_q(21, 0, 0, 0, 0, 7)?[0] as usize;
                let Some((facs, cols, scale)) = expr_num_derive(r.a[0], r.a[1], max_fac)? else {
                    r.out[0] = 0;
                    return Ok(());
                };
                let d = &mut *(r.a[2] as usize as *mut CSiftAggDerive);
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
                d.else_len = (4 * n) as c_int;
                d.aux = i64::from(scale);
                d.src = cols[facs[0].col_idx];
                r.out[0] = 1;
            }
            // 46: sift_vn_derive(d, cond, prefix, nprefix, bs, out)
            46 => {
                host_result!(sift_rs_vn_derive(
                    r.a[0] as usize as *const CSiftAggDerive,
                    r.a[1] as usize as *const *mut CSiftVec,
                    r.a[2] as usize as *const CSiftVec,
                    r.i[0] as c_int,
                    r.a[3] as usize as *const CSiftBatchSel,
                    r.a[4] as usize as *mut CSiftVxOut
                ))?;
            }
            // 47: sift_vn_filter_to_case(a)
            47 => {
                let a = r.a[0];
                r.out[0] = if a == 0 || pg_fields::agg_filter(a as *const _) == 0 {
                    0
                } else {
                    expr_num_rewrite(1, a, false)?
                };
            }
            // 48: sift_vn_bind_agg(a, nonempty_groups)
            48 => {
                let a = r.a[0];
                r.out[0] = if aggref_is_plain_var_or_star(a)? {
                    0
                } else {
                    expr_num_rewrite(2, a, r.i[0] != 0)?
                };
            }
            // 49: internal mutator callback for mode 3/4 on an expression tree
            49 => {
                r.out[0] = num_mut_step(r.a[0], r.i[0])?;
            }
            // 53: internal mutator callback for `pgexpr_renumber`
            53 => {
                let ctx = &*(r.a[1] as usize as *const RenumCtx);
                r.out[0] = renum_step(r.a[0], ctx)?;
            }
            // 50: sift_vn_rewrite_aggs_opts(expr, rewrite)
            50 => {
                r.out[0] = vn_rewrite_aggs(r.a[0], r.i[0] != 0)?;
            }
            // 51: sift_vn_rewrite_tlist_opts(tlist, rewrite)
            51 => {
                let tlist = r.a[0];
                let rewrite = r.i[0] != 0;
                let n = pg_fields::length(tlist as *const _) as i64;
                let mut out_nodes = Vec::with_capacity(n.max(0) as usize);
                for i in 0..n {
                    let te = pg_fields::nth(tlist as *const _, i);
                    let flags = pg_fields::target_info(te as *const _);
                    let sgref = ((flags >> 1) & 0xffff_ffff) as u32;
                    let expr = pg_fields::target_expr(te as *const _);
                    let new_expr = if sgref != 0 {
                        expr
                    } else {
                        vn_rewrite_aggs(expr, rewrite)?
                    };
                    out_nodes.push(s1_ast_q(21, te, new_expr, 0, 0, 5)?[0]);
                }
                r.out[0] = pg_node_list(&out_nodes, false)?;
            }
            // 52: sift_vn_rewrite_target_opts(target, rewrite)
            52 => {
                let target = r.a[0];
                let rewrite = r.i[0] != 0;
                let exprs = s1_ast_6(21, [target, 0, 0, 0, 0, 0], 6, -1)?[0];
                let n = pg_fields::length(exprs as *const _) as i64;
                let mut out_nodes = Vec::with_capacity(n.max(0) as usize);
                for i in 0..n {
                    let e = pg_fields::nth(exprs as *const _, i);
                    let sgref = s1_ast_6(21, [target, 0, 0, 0, 0, 0], 6, i)?[0];
                    out_nodes.push(if sgref != 0 {
                        e
                    } else {
                        vn_rewrite_aggs(e, rewrite)?
                    });
                }
                r.out[0] = pg_node_list(&out_nodes, false)?;
            }
            _ => {
                return Err(SiftError::invalid(format!(
                    "s1_expr: unknown entry {entry}"
                )));
            }
        }
        Ok(())
    }
}
