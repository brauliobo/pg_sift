//! Full Rust implementation of `src/agg/expr/{pg,num}.h`, replacing
//! `agg_plan_expr_eval.c` (676 LOC) and `agg_plan_expr_num.c` (387 LOC).

use core::ffi::{CStr, c_int};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::{
    BPCHAROID, DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
    VARCHAROID,
};
use sift_agg_vexpr::VAL_CACHE_INIT_CAP;
use sift_host::SiftError;

use crate::agg_exec_f2_ffi::expr_str::{CSiftAggCol, CSiftAggDerive, CSiftVxOut};
use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec, SVEC_DATUM, SVEC_I64, SVEC_STRVIEW};
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, CSiftAggSpec};
use crate::r3_core_ffi::expr_eval_ffi::{
    CSiftAggPgExpr, CSiftAggPgIn, MAX_COLS, expr_eval_dispatch,
};
use crate::r3_core_ffi::expr_num_ffi::{expr_num_derive, expr_num_rewrite};
use crate::r3_core_ffi::expr_plan_ffi::expr_plan_run;
use crate::r3_core_ffi::host_cb::{pg_bool, pg_op, pg_slice};

use crate::agg::plan::expr::coalesce::{
    CSiftValCache, CSiftValSlot, sift_rs_has_float_sum_avg_native, sift_rs_pgexpr_derive_end,
    sift_rs_val_cache_init_fields,
};
use crate::agg::plan::expr::numeric::sift_rs_vn_derive;
use crate::agg::plan::s1::host::{
    S1Io, pg_list_op, s1_ast_6, s1_ast_q, s1_exec_6, s1_exec_q, s1_tree_mut,
};

const SIFT_AGG_PGX_RELID: u64 = 1;

use crate::agg::plan::consts::SIFT_AGG_PGX_INTS;
const SVD_URL_HOST: u32 = 2;
const SVD_CASE_STR: u32 = 4;
use crate::abi::consts::SVD_PG_EXPR;
use crate::agg::plan::consts::SVD_NUM_EXPR;

use crate::agg::plan::consts::TAG_AGGREF;
use crate::agg::plan::consts::TAG_CONST;
use crate::agg::plan::consts::TAG_LIST;
use crate::agg::plan::consts::TAG_VAR;

const F_AVG_FLOAT4: u32 = 2104;
const F_AVG_FLOAT8: u32 = 2105;
const F_SUM_FLOAT4: u32 = 2110;
const F_SUM_FLOAT8: u32 = 2111;

const WHY_CONST_GROUP: &CStr =
    c"its group keys read no column: the one group is a row of the process that read some";
const WHY_GENERIC_DIST: &CStr = c"a group key of a type the scan does not group by its bytes is held by codes of the process that read it";
const WHY_EXPR_UNSAFE: &CStr =
    c"an expression it computes reads a value the leader sets or runs a function that is not parallel safe";
const WHY_COND_UNSAFE: &CStr =
    c"a condition it tests reads a value the leader sets or runs a function that is not parallel safe";
const WHY_LIMIT_UNSAFE: &CStr =
    c"its LIMIT or OFFSET reads a value the leader sets or runs a function that is not parallel safe";

/// C-ABI mirror of `SiftAggPgItem` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CSiftAggPgItem {
    pub(crate) expr: u64,
    pub(crate) restype: u32,
    pub(crate) nin: c_int,
    pub(crate) col: [CSiftAggCol; MAX_COLS],
}

pub(crate) fn pgexpr_exec(e: u64) -> Result<bool, SiftError> {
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

pub(crate) fn pgexpr_resolve(x: &mut CSiftAggPgExpr) -> Result<u32, SiftError> {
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
    let item = pg_op(2, s.pgexpr as usize as u64, 0, i64::from(at))?;
    out.expr = pg_op(2, item, 0, 0)?;
    let ints = pg_op(2, item, 0, 1)?;
    out.restype = s1_ast_q(2, ints, 0, 0, 0, 0)?[0] as u32;
    let ilen = pg_op(1, ints, 0, 0)? as i64;
    let nin = ((ilen - 1) / SIFT_AGG_PGX_INTS).max(0) as usize;
    out.nin = nin as c_int;
    for i in 0..nin {
        let p = 1 + SIFT_AGG_PGX_INTS * (i as i64);
        // SAFETY: zero-init `CSiftAggCol`.
        let mut c: CSiftAggCol = unsafe { core::mem::zeroed() };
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
    if x.is_null() {
        return Ok(());
    }
    // SAFETY: `x` is non-null and valid.
    let vc = unsafe { (*x).val_cache };
    if vc.is_null() {
        return Ok(());
    }
    // SAFETY: `vc` is valid.
    let (ccx, is_text) = unsafe { ((*vc).cache_cx as usize as u64, (*vc).is_text) };
    let _ = s1_exec_q(1, ccx, 0, 0, 0, 2)?;
    let slots_bytes = (VAL_CACHE_INIT_CAP * size_of::<CSiftValSlot>()) as u64;
    let slots = s1_exec_q(1, ccx, slots_bytes, 0, 0, 1)?[0] as usize as *mut CSiftValSlot;
    // SAFETY: `vc` and `slots` are valid.
    unsafe { sift_rs_val_cache_init_fields(vc, slots, is_text) };
    Ok(())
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
    let ety = pg_op(6, e, 0, 0)?;
    let tb = s1_ast_q(21, ety, 0, 0, 0, 1)?[0];
    xr.slot = slot as usize as *mut core::ffi::c_void;
    xr.econtext = ec as usize as *mut core::ffi::c_void;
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
        xr.result_cx = rcx as usize as *mut core::ffi::c_void;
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
    let xp = s1_exec_q(1, cx, size_of::<CSiftAggPgExpr>() as u64, 0, 0, 1)?[0];
    let x = xp as usize as *mut CSiftAggPgExpr;
    // SAFETY: freshly zero-allocated `CSiftAggPgExpr`.
    let xr = unsafe { &mut *x };
    xr.cx = cx as usize as *mut core::ffi::c_void;
    xr.nin = nin;
    let n = (nin.max(0) as usize).min(MAX_COLS);
    for i in 0..n {
        // SAFETY: `pin` covers `n` elements.
        let mut p = unsafe { *pin.add(i) };
        p.typid = pg_op(6, u64::from(p.typid), 0, 3)? as u32;
        xr.inputs[i] = p;
    }
    let _ = pgexpr_open_pg(cx, ps, e, xr)?;
    // SAFETY: `x` is valid for mode 7 (`coal_plan_init`).
    let _ = unsafe { expr_plan_run(7, e, 0, 0, false, x) }?;
    if nin == 1 && matches!(xr.inputs[0].typid, TIMESTAMPOID | TIMESTAMPTZOID) {
        let _ = s1_exec_6(
            5,
            [cx, e, (&mut xr.step as *mut _) as usize as u64, 0, 0, 0],
            6,
            0,
        )?;
    } else if nin == 1
        && !xr.coal.active
        && !pg_bool(8, e, 0, 0)?
        && matches!(
            xr.inputs[0].typid,
            DATEOID | INT2OID | INT4OID | INT8OID | TEXTOID | VARCHAROID | BPCHAROID
        )
        // SAFETY: `pgx` unused for mode 8 (`cache_ok`).
        && unsafe { expr_plan_run(8, ps, e, 0, false, ptr::null_mut()) }?.2
    {
        let vc_ptr = s1_exec_q(1, cx, size_of::<CSiftValCache>() as u64, 0, 0, 1)?[0] as usize
            as *mut CSiftValCache;
        let ccx = s1_exec_q(1, cx, c"sift expr cache".as_ptr() as usize as u64, 0, 0, 4)?[0];
        let slots_bytes = (VAL_CACHE_INIT_CAP * size_of::<CSiftValSlot>()) as u64;
        let slots = s1_exec_q(1, ccx, slots_bytes, 0, 0, 1)?[0] as usize as *mut CSiftValSlot;
        let is_text = matches!(xr.inputs[0].typid, TEXTOID | VARCHAROID | BPCHAROID);
        // SAFETY: `vc_ptr` and `slots` are freshly allocated.
        unsafe {
            (*vc_ptr).cache_cx = ccx as usize as *mut sift_abi::HostMemCtx;
            sift_rs_val_cache_init_fields(vc_ptr, slots, is_text);
        }
        xr.val_cache = vc_ptr;
    }
    Ok(xp)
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
    let xp = pgexpr_open(cx, 0, it.expr, it.nin, pin)?;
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
    let ewn = pg_op(1, ew, 0, 0)? as i64;
    for i in 0..ewn {
        let step = pg_op(2, ew, 0, i)?;
        let item = if pg_op(9, step, 0, 0)? == TAG_LIST {
            pg_op(2, step, 0, 0)?
        } else {
            step
        };
        nodes.push(item);
    }
    for d in 0..(x.ndims.max(0) as usize).min(x.on.len()) {
        nodes.push(x.on[d] as usize as u64);
    }
    pg_slice(1, 0, 0, 0, &nodes, &[])
}

fn spec_expr_serial_why(root: u64, s: &CSiftAggSpec) -> Result<u64, SiftError> {
    let pgl = s.pgexpr as usize as u64;
    let npg = pg_op(1, pgl, 0, 0)? as i64;
    for i in 0..npg {
        let item = pg_op(2, pgl, 0, i)?;
        if leader_only(root, pg_op(2, item, 0, 0)?)? {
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
    if pg_op(16, a, 0, 2)? != 0 {
        return Ok(false);
    }
    let args = pg_op(16, a, 0, 1)?;
    if args == 0 {
        return Ok(true);
    }
    if pg_op(1, args, 0, 0)? == 1 {
        let te = pg_op(2, args, 0, 0)?;
        let expr = pg_op(18, te, 0, 0)?;
        return Ok(pg_op(9, expr, 0, 0)? == TAG_VAR);
    }
    Ok(false)
}

struct RenumCtx {
    relid: u32,
    elem_relid: u32,
    vars: u64,
}

pub(crate) fn pgexpr_renumber(
    e: u64,
    relid: u64,
    elem_relid: u64,
    vars: u64,
) -> Result<u64, SiftError> {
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
    if n == 0 {
        return Ok(0);
    }
    if pg_op(9, n, 0, 0)? == TAG_VAR {
        let vp = pg_op(10, n, 0, 0)?;
        let vno = (vp & 0xffff) as u32;
        let vatt = ((vp >> 16) & 0xffff) as i16;
        if vno == ctx.relid || (ctx.elem_relid != 0 && vno == ctx.elem_relid) {
            let nv = pg_op(1, ctx.vars, 0, 0)? as i64;
            for k in 0..nv {
                let w = pg_op(2, ctx.vars, 0, k)?;
                let wp = pg_op(10, w, 0, 0)?;
                if (wp & 0xffff) as u32 == vno && ((wp >> 16) & 0xffff) as i16 == vatt {
                    return Ok(s1_ast_q(19, n, SIFT_AGG_PGX_RELID, 0, 0, k + 1)?[0]);
                }
            }
            return Err(SiftError::InvalidParam {
                msg: "a column of an expression of the aggregate scan is not among its inputs"
                    .into(),
            });
        }
    }
    s1_tree_mut(n, 53, (ctx as *const RenumCtx) as usize as u64, 0)
}

fn num_mut_step(n: u64, mode: i64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    if pg_op(9, n, 0, 0)? == TAG_AGGREF {
        let r = if aggref_is_plain_var_or_star(n)? {
            pg_op(4, n, 0, 0)?
        } else {
            expr_num_rewrite(mode as c_int, n, false)?
        };
        if r != 0 {
            return Ok(r);
        }
    }
    s1_tree_mut(n, 49, 0, mode)
}

fn vn_rewrite_aggs(expr: u64, rewrite: bool) -> Result<u64, SiftError> {
    if !rewrite || expr == 0 {
        return Ok(expr);
    }
    let tag = pg_op(9, expr, 0, 0)?;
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

pub(crate) fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    match entry {
        // 20: sift_agg_pgexpr_exec(e)
        20 => {
            r.out[0] = u64::from(pgexpr_exec(r.a[0])?);
        }
        // 21: sift_agg_case_count_pred(e, sum, res_out)
        21 => {
            // SAFETY: `pgx` unused for mode 2.
            let (pred, res, _) =
                unsafe { expr_plan_run(2, r.a[0], 0, 0, r.i[0] != 0, ptr::null_mut()) }?;
            r.out[0] = pred;
            r.out[1] = res;
        }
        // 22: sift_agg_strip_zero_interval(e)
        22 => {
            // SAFETY: `pgx` unused for mode 3.
            r.out[0] = unsafe { expr_plan_run(3, r.a[0], 0, 0, false, ptr::null_mut()) }?.0;
        }
        // 23: sift_agg_pgexpr_plan_ok[_bound](root, e, bound)
        23 => {
            // SAFETY: `pgx` unused for mode 4.
            r.out[0] = u64::from(
                unsafe { expr_plan_run(4, r.a[0], r.a[1], 0, r.i[0] != 0, ptr::null_mut()) }?.2,
            );
        }
        // 24: sift_agg_pgexpr_vars(e, relid, elem_relid) -> out[0]=ok, out[1]=vars
        24 => {
            // SAFETY: `pgx` unused for mode 5.
            let (vl, _, ok) =
                unsafe { expr_plan_run(5, r.a[0], r.a[1], r.a[2], false, ptr::null_mut()) }?;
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
            if pg_op(9, e, 0, 0)? == TAG_VAR
                // SAFETY: `pgx` unused for mode 4.
                || !unsafe { expr_plan_run(4, root, e, 0, false, ptr::null_mut()) }?.2
            {
                r.out[0] = 0;
                return Ok(());
            }
            // SAFETY: `pgx` unused for mode 5.
            let (vars, _, vok) =
                unsafe { expr_plan_run(5, e, relid, elem_relid, false, ptr::null_mut()) }?;
            if !vok || (vars == 0 && needs_col) {
                r.out[0] = 0;
                return Ok(());
            }
            let rt = pg_op(6, pg_op(6, e, 0, 0)?, 0, 3)? as u32;
            r.out[1] = u64::from(rt);
            let mut ints = pg_list_op(0, [u64::from(rt), 0, 0, 0, 0, 0])?;
            let nvars = pg_op(1, vars, 0, 0)? as i64;
            // SAFETY: `d_ptr` is a valid writable `CSiftAggDerive`.
            let d = unsafe { &mut *(d_ptr as usize as *mut CSiftAggDerive) };
            for i in 0..nvars {
                let v = pg_op(2, vars, 0, i)?;
                // SAFETY: zero-init `CSiftAggCol`.
                let mut col: CSiftAggCol = unsafe { core::mem::zeroed() };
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
            // SAFETY: `items_ptr` points to caller's `List *` pointer.
            let items = unsafe { *(items_ptr as usize as *const u64) };
            let nitems = pg_op(1, items, 0, 0)? as i64;
            let mut at = 0i64;
            while at < nitems {
                let seen = pg_op(2, items, 0, at)?;
                if pg_bool(3, seen, item, 0)? {
                    break;
                }
                at += 1;
            }
            if at == nitems {
                let new_items = pg_list_op(3, [items, item, 0, 0, 0, 0])?;
                // SAFETY: `items_ptr` is writable.
                unsafe { *(items_ptr as usize as *mut u64) = new_items };
            }
            d.kind = SVD_PG_EXPR;
            d.aux = at;
            r.out[0] = 1;
        }
        // 27: sift_agg_pgexpr_item_at(s, at, out)
        27 => {
            // SAFETY: valid `spec` and `out`.
            let (s, out) = unsafe {
                (
                    &*(r.a[0] as usize as *const CSiftAggSpec),
                    &mut *(r.a[1] as usize as *mut CSiftAggPgItem),
                )
            };
            pgexpr_item_at(s, r.i[0] as c_int, out)?;
        }
        // 28: pgexpr_vec_type, 29: pgexpr_sourceless, 30: derive_vec_type
        28..=30 => {
            // SAFETY: valid `spec` and `d`.
            let (s, d) = unsafe {
                (
                    &*(r.a[0] as usize as *const CSiftAggSpec),
                    &*(r.a[1] as usize as *const CSiftAggDerive),
                )
            };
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
            // SAFETY: valid `spec`.
            let s = unsafe { &*(r.a[0] as usize as *const CSiftAggSpec) };
            let mut n = 0i64;
            for k in 0..(s.nderive.max(0) as usize) {
                if s.derive[k].kind == SVD_PG_EXPR {
                    // SAFETY: zero-init item.
                    let mut it: CSiftAggPgItem = unsafe { core::mem::zeroed() };
                    pgexpr_item_at(s, s.derive[k].aux as c_int, &mut it)?;
                    n += i64::from(it.nin);
                }
            }
            r.out[0] = n as u64;
        }
        // 32: sift_agg_spec_serial_why(root, s)
        32 => {
            let root = r.a[0];
            // SAFETY: valid `spec`.
            let s = unsafe { &*(r.a[1] as usize as *const CSiftAggSpec) };
            if s.constant_groups {
                r.out[0] = WHY_CONST_GROUP.as_ptr() as usize as u64;
                return Ok(());
            }
            let mut distinct = false;
            for j in 0..(s.naggs.max(0) as usize) {
                // SAFETY: `j < s.naggs`.
                let kind = unsafe { (*s.agg.add(j)).kind };
                if s1_ast_q(21, u64::from(kind), 0, 0, 0, 3)?[0] != 0 {
                    distinct = true;
                    break;
                }
            }
            if distinct {
                for i in 0..(s.nkeys.max(0) as usize) {
                    // SAFETY: `i < s.nkeys`.
                    let kptr = unsafe { s.key.add(i) } as usize as u64;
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
            // SAFETY: valid `spec`.
            let s = unsafe { &*(r.a[1] as usize as *const CSiftAggSpec) };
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
            // SAFETY: valid `x` and `in`.
            let (res, isnull) = unsafe {
                crate::r3_core_ffi::expr_eval_ffi::eval_one_row_pub(
                    &mut *x,
                    r.a[1] as usize as *const *const CSiftVec,
                    row,
                    (*x).result_cx as usize as u64,
                    false,
                )?
            };
            // SAFETY: `row < VEC_LEN`.
            unsafe {
                (*x).vals[usize::from(row)] = res as usize;
                (*x).isnull[usize::from(row)] = isnull;
            }
        }
        // 37: sift_agg_pgexpr_eval / coal_derive / derive_row / derive (mode in i[0])
        37 => {
            let x = r.a[0] as usize as *mut CSiftAggPgExpr;
            // SAFETY: `x` is valid.
            let (res_native, restype) = unsafe { ((*x).res_native, (*x).restype) };
            let rvt = if res_native {
                s1_ast_q(21, u64::from(restype), 0, 0, 0, 0)?[1] as u32
            } else {
                SVEC_DATUM
            };
            // SAFETY: pointers come from C callers upholding `SiftAggPgExpr` contract.
            unsafe {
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
        }
        // 38: sift_agg_pgexpr_resolve(x)
        38 => {
            // SAFETY: valid `x`.
            let _ = pgexpr_resolve(unsafe { &mut *(r.a[0] as usize as *mut CSiftAggPgExpr) })?;
        }
        // 39: sift_agg_pgexpr_derive_end(x, bs, all_valid, out)
        39 => {
            // SAFETY: valid `x`, `bs`, `out`.
            let x = unsafe { &*(r.a[0] as usize as *const CSiftAggPgExpr) };
            let rvt = if x.res_native {
                s1_ast_q(21, u64::from(x.restype), 0, 0, 0, 0)?[1] as u32
            } else {
                SVEC_DATUM
            };
            // SAFETY: valid `bs` and `out`.
            unsafe {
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
        }
        // 40: sift_agg_pgexpr_derive_begin(x, out)
        40 => {
            let _ = s1_exec_q(1, 0, 0, 0, 0, 5)?;
            // SAFETY: valid `x` and `out`.
            let (x, out) = unsafe {
                (
                    &mut *(r.a[0] as usize as *mut CSiftAggPgExpr),
                    &mut *(r.a[1] as usize as *mut CSiftVxOut),
                )
            };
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
            // SAFETY: valid `spec` and `d`.
            let (s, d) = unsafe {
                (
                    &*(r.a[1] as usize as *const CSiftAggSpec),
                    &*(r.a[2] as usize as *const CSiftAggDerive),
                )
            };
            // SAFETY: zero-init `CSiftAggPgItem`.
            let mut it: CSiftAggPgItem = unsafe { core::mem::zeroed() };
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
                // SAFETY: `in_out` has space for `it.nin` pointers.
                unsafe { *in_out.add(i) = vec_ptr as usize as *const CSiftVec };
                pin[i] = CSiftAggPgIn {
                    typid: c.typid,
                    scale: c.scale,
                };
            }
            r.out[0] = pgexpr_of(cx, s, d, &it, pin.as_ptr())?;
        }
        // 42: sift_agg_pgexpr_of(cx, s, d, it, pin)
        42 => {
            // SAFETY: valid `s`, `d`, `it`.
            let (s, d, it) = unsafe {
                (
                    &*(r.a[1] as usize as *const CSiftAggSpec),
                    &*(r.a[2] as usize as *const CSiftAggDerive),
                    &*(r.a[3] as usize as *const CSiftAggPgItem),
                )
            };
            r.out[0] = pgexpr_of(r.a[0], s, d, it, r.a[4] as usize as *const CSiftAggPgIn)?;
        }
        // 43: sift_agg_has_float_sum_avg(spec)
        43 => {
            // SAFETY: valid `spec`.
            if unsafe {
                sift_rs_has_float_sum_avg_native(r.a[0] as usize as *const core::ffi::c_void)
            } {
                r.out[0] = 1;
                return Ok(());
            }
            // SAFETY: valid `spec`.
            let s = unsafe { &*(r.a[0] as usize as *const CSiftAggSpec) };
            let list = if !s.gen_written.is_null() {
                s.gen_written as usize as u64
            } else {
                s.genref as usize as u64
            };
            let n = pg_op(1, list, 0, 0)? as i64;
            for i in 0..n {
                let a = pg_op(2, list, 0, i)?;
                let fnoid = pg_op(16, a, 0, 0)? as u32;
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
            // SAFETY: valid `CSiftAggExt`.
            let x = unsafe { &*(r.a[0] as usize as *const CSiftAggExt) };
            r.out[0] = ext_exprs(x)?;
        }
        // 45: sift_vn_derive_of(rs, e, d)
        45 => {
            let max_fac = s1_ast_q(21, 0, 0, 0, 0, 7)?[0] as usize;
            let Some((facs, cols, scale)) = expr_num_derive(r.a[0], r.a[1], max_fac)? else {
                r.out[0] = 0;
                return Ok(());
            };
            // SAFETY: valid writable `CSiftAggDerive`.
            let d = unsafe { &mut *(r.a[2] as usize as *mut CSiftAggDerive) };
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
            crate::guard::host_try(|eb| {
                // SAFETY: caller upholds `sift_vn_derive` pointer contracts.
                unsafe {
                    sift_rs_vn_derive(
                        r.a[0] as usize as *const CSiftAggDerive,
                        r.a[1] as usize as *const *mut CSiftVec,
                        r.a[2] as usize as *const CSiftVec,
                        r.i[0] as c_int,
                        r.a[3] as usize as *const CSiftBatchSel,
                        r.a[4] as usize as *mut CSiftVxOut,
                        eb,
                    )
                }
            })?;
        }
        // 47: sift_vn_filter_to_case(a)
        47 => {
            let a = r.a[0];
            r.out[0] = if a == 0 || pg_op(16, a, 0, 2)? == 0 {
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
            // SAFETY: `r.a[1]` points to live `RenumCtx` on our Rust stack.
            let ctx = unsafe { &*(r.a[1] as usize as *const RenumCtx) };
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
            let n = pg_op(1, tlist, 0, 0)? as i64;
            let mut out_nodes = Vec::with_capacity(n.max(0) as usize);
            for i in 0..n {
                let te = pg_op(2, tlist, 0, i)?;
                let flags = pg_op(18, te, 0, 1)?;
                let sgref = ((flags >> 1) & 0xffff_ffff) as u32;
                let expr = pg_op(18, te, 0, 0)?;
                let new_expr = if sgref != 0 {
                    expr
                } else {
                    vn_rewrite_aggs(expr, rewrite)?
                };
                out_nodes.push(s1_ast_q(21, te, new_expr, 0, 0, 5)?[0]);
            }
            r.out[0] = pg_slice(1, 0, 0, 0, &out_nodes, &[])?;
        }
        // 52: sift_vn_rewrite_target_opts(target, rewrite)
        52 => {
            let target = r.a[0];
            let rewrite = r.i[0] != 0;
            let exprs = s1_ast_6(21, [target, 0, 0, 0, 0, 0], 6, -1)?[0];
            let n = pg_op(1, exprs, 0, 0)? as i64;
            let mut out_nodes = Vec::with_capacity(n.max(0) as usize);
            for i in 0..n {
                let e = pg_op(2, exprs, 0, i)?;
                let sgref = s1_ast_6(21, [target, 0, 0, 0, 0, 0], 6, i)?[0];
                out_nodes.push(if sgref != 0 {
                    e
                } else {
                    vn_rewrite_aggs(e, rewrite)?
                });
            }
            r.out[0] = pg_slice(1, 0, 0, 0, &out_nodes, &[])?;
        }
        _ => {
            return Err(SiftError::InvalidParam {
                msg: format!("s1_expr: unknown entry {entry}"),
            });
        }
    }
    Ok(())
}
