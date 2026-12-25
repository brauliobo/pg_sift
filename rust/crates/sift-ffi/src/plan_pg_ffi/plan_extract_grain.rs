//! Rust replacement for `plan_extract.c`:
//! PG path disabled comparisons, single-pass `QueryIr` + `StoreCatalogSnapshot`
//! extraction, calendar grain & `date_trunc` extraction, fact compilation, and
//! DISTINCT / semi-scope rewrite helpers.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::planner_ir_ffi::ir_builder::{
    SiftRsRelDesc, sift_rs_catalog_add_store, sift_rs_catalog_drop, sift_rs_catalog_new,
    sift_rs_query_ir_add_const_expr, sift_rs_query_ir_add_cte, sift_rs_query_ir_add_existing_path,
    sift_rs_query_ir_add_node_expr, sift_rs_query_ir_add_qual, sift_rs_query_ir_add_rel,
    sift_rs_query_ir_add_sort_group, sift_rs_query_ir_add_target, sift_rs_query_ir_add_var_expr,
    sift_rs_query_ir_drop, sift_rs_query_ir_new,
};
use crate::planner_ir_ffi::qual_jsonb_ffi::{
    sift_rs_calendar_grain_step, sift_rs_calendar_grain_unit, sift_rs_date_trunc_unit,
};
use crate::planner_ir_ffi::{SiftRsCatalog, SiftRsPathCost, SiftRsQueryIr};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::{
    SiftPmLeafArgs, leaf_op, leaf_q, list_len, list_nth, node_kind, pg_str_eq_ci,
    sift_agg_rel_scannable, sift_agg_utc_zone, sift_pg_cost_params, sift_pg_path_disabled_nodes,
    sift_pg_plan_caps, strip_relabel_node,
};

use super::plan_extract::*;
/* ---- 3. Calendar Grain & date_trunc Extraction ---- */

#[derive(Copy, Clone)]
struct GrainChain {
    clock: u8,
    keep: i32,
    stays: i32,
}

#[repr(C)]
struct GrainWalkCtx {
    relid: u32,
    keep: i32,
    any: bool,
}

fn grain_unit_from_const(
    args: *const c_void,
    is_field: bool,
) -> Result<Option<(i32, i32)>, SiftError> {
    let Some(datum) = super::text_const_datum(list_nth(args, 0)) else {
        return Ok(None);
    };
    let mut a = SiftPmLeafArgs::default();
    a.u[0] = datum;
    leaf_op(7, &mut a)?;
    let name = a.p[0].cast::<c_char>();
    let (mut keep, mut stays) = (0i32, 0i32);
    // SAFETY: `name` is a valid C string.
    let ok = unsafe {
        sift_rs_calendar_grain_unit(is_field, name, cstr_len(name), &mut keep, &mut stays)
    };
    // SAFETY: `name` was palloc'd.
    unsafe { sift_host_free(name.cast()) };
    Ok(ok.then_some((keep, stays)))
}

fn grain_chain_of(n: *const c_void, relid: u32) -> Result<Option<GrainChain>, SiftError> {
    let n = strip_relabel_node(n);
    if n.is_null() {
        return Ok(None);
    }
    let k = node_kind(n);
    if k == 3 {
        let mut fi = [0u64; 5];
        let _ = leaf_q(2, n, fi.as_mut_ptr().cast(), 1);
        let fid = fi[0] as u32;
        let args = fi[4] as usize as *const c_void;
        let nargs = list_len(args);
        if nargs == 0 {
            return Ok(None);
        }
        let mut arg = list_nth(args, nargs - 1);
        let in_clock;
        let mut own = GrainChain {
            clock: PG_CK_PLAIN,
            keep: 0,
            stays: ALL_CELLS,
        };
        match fid {
            F_DATE_TRUNC_TEXT_TIMESTAMP | F_DATE_TRUNC_TEXT_TIMESTAMPTZ => {
                in_clock = if fid == F_DATE_TRUNC_TEXT_TIMESTAMP {
                    PG_CK_PLAIN
                } else {
                    PG_CK_LOCAL
                };
                own.clock = in_clock;
                let Some((kp, st)) = grain_unit_from_const(args, false)? else {
                    return Ok(None);
                };
                own.keep = kp;
                own.stays = st;
            }
            F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT => {
                if nargs < 3 {
                    return Ok(None);
                }
                arg = list_nth(args, 1);
                in_clock = PG_CK_UTC;
                own.clock = PG_CK_UTC;
                // SAFETY: pure check.
                if !unsafe { sift_agg_utc_zone(list_nth(args, 2)) } {
                    return Ok(None);
                }
                let Some((kp, st)) = grain_unit_from_const(args, false)? else {
                    return Ok(None);
                };
                own.keep = kp;
                own.stays = st;
            }
            F_EXTRACT_TEXT_DATE
            | F_EXTRACT_TEXT_TIMESTAMP
            | F_DATE_PART_TEXT_DATE
            | F_DATE_PART_TEXT_TIMESTAMP
            | F_EXTRACT_TEXT_TIMESTAMPTZ
            | F_DATE_PART_TEXT_TIMESTAMPTZ => {
                in_clock = if matches!(
                    fid,
                    F_EXTRACT_TEXT_TIMESTAMPTZ | F_DATE_PART_TEXT_TIMESTAMPTZ
                ) {
                    PG_CK_LOCAL
                } else {
                    PG_CK_PLAIN
                };
                own.clock = PG_CK_NUMBER;
                let Some((kp, st)) = grain_unit_from_const(args, true)? else {
                    return Ok(None);
                };
                own.keep = kp;
                own.stays = st;
            }
            F_TIMEZONE_TEXT_TIMESTAMPTZ => {
                in_clock = PG_CK_UTC;
                own.clock = PG_CK_PLAIN;
                // SAFETY: pure check.
                if nargs != 2 || !unsafe { sift_agg_utc_zone(list_nth(args, 0)) } {
                    return Ok(None);
                }
            }
            F_TIMESTAMP_DATE | F_TIMESTAMPTZ_DATE => {
                in_clock = PG_CK_PLAIN;
                own.clock = if fid == F_TIMESTAMP_DATE {
                    PG_CK_PLAIN
                } else {
                    PG_CK_LOCAL
                };
            }
            F_DATE_TIMESTAMP | F_DATE_TIMESTAMPTZ => {
                in_clock = if fid == F_DATE_TIMESTAMP {
                    PG_CK_PLAIN
                } else {
                    PG_CK_LOCAL
                };
                own.clock = PG_CK_PLAIN;
                own.keep = SIFT_AGG_CELL_DAY;
            }
            _ => return Ok(None),
        }
        let Some(inner) = grain_chain_of(arg, relid)? else {
            return Ok(None);
        };
        let mut out = GrainChain {
            clock: 0,
            keep: 0,
            stays: 0,
        };
        // SAFETY: out pointers are writable.
        let ok = unsafe {
            sift_rs_calendar_grain_step(
                in_clock,
                own.clock,
                own.keep,
                own.stays,
                inner.clock,
                inner.keep,
                inner.stays,
                &mut out.clock,
                &mut out.keep,
                &mut out.stays,
            )
        };
        return Ok(ok.then_some(out));
    }
    if k != 1 {
        return Ok(None);
    }
    let mut vi = [0u64; 6];
    let _ = leaf_q(2, n, vi.as_mut_ptr().cast(), 3);
    let vartype = vi[3] as u32;
    if (vi[0] as u32) != relid
        || (vi[2] as u32) != 0
        || !matches!(vartype, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
    {
        return Ok(None);
    }
    Ok(Some(GrainChain {
        clock: if vartype == TIMESTAMPTZOID {
            PG_CK_UTC
        } else {
            PG_CK_PLAIN
        },
        keep: 0,
        stays: ALL_CELLS,
    }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_grain_walker_node(n: *mut c_void, ctx: *mut c_void) -> bool {
    if n.is_null() {
        return false;
    }
    let mut stop = false;
    super::pg_call(|| {
        // SAFETY: `ctx` points to `GrainWalkCtx`.
        let c = unsafe { &mut *ctx.cast::<GrainWalkCtx>() };
        if let Some(ch) = grain_chain_of(n, c.relid)? {
            c.keep &= ch.keep;
            c.any = true;
            stop = c.keep == 0;
            return Ok(());
        }
        if node_kind(n) == 1 {
            c.keep = 0;
            stop = true;
            return Ok(());
        }
        stop = super::walk_ast_sub(0, n, ctx)?;
        Ok(())
    });
    stop
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_calendar_grains(e: *const c_void, relid: u32) -> c_int {
    let mut c = GrainWalkCtx {
        relid,
        keep: ALL_CELLS,
        any: false,
    };
    // SAFETY: `e` and `&mut c` are valid.
    let _ = unsafe { sift_rs_plan_grain_walker_node(e.cast_mut(), (&raw mut c).cast()) };
    if c.any { c.keep } else { 0 }
}

fn const_text_eq(node: *const c_void, expected: &str) -> Result<bool, SiftError> {
    if node_kind(node) != 2 {
        return Ok(false);
    }
    let mut c = [0u64; 4];
    let _ = leaf_q(2, node, c.as_mut_ptr().cast(), 0);
    if c[0] != 0 || (c[1] as u32) != TEXTOID {
        return Ok(false);
    }
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 14;
    a.u[0] = c[2];
    leaf_op(6, &mut a)?;
    let s = a.u[0] as usize as *mut c_char;
    let ok = pg_str_eq_ci(s, expected);
    // SAFETY: `s` was palloc'd.
    unsafe { sift_host_free(s.cast()) };
    Ok(ok)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_date_trunc_unit(
    node: *const c_void,
    stride_us: *mut i64,
) -> bool {
    if node_kind(node) != 2 {
        return false;
    }
    let mut c = [0u64; 4];
    let _ = leaf_q(2, node, c.as_mut_ptr().cast(), 0);
    if c[0] != 0 || (c[1] as u32) != TEXTOID {
        return false;
    }
    let mut ok = false;
    super::pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 14;
        a.u[0] = c[2];
        leaf_op(6, &mut a)?;
        let s = a.u[0] as usize as *mut c_char;
        // SAFETY: `s` and `stride_us` are valid.
        ok = unsafe { sift_rs_date_trunc_unit(s, cstr_len(s), stride_us) };
        // SAFETY: `s` was palloc'd.
        unsafe { sift_host_free(s.cast()) };
        Ok(())
    });
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_date_trunc_source(
    expr: *const c_void,
    stride_us: *mut i64,
) -> *const c_void {
    if node_kind(expr) != 3 {
        return ptr::null();
    }
    let mut out: *const c_void = ptr::null();
    super::pg_call(|| {
        let mut fi = [0u64; 5];
        let _ = leaf_q(2, expr, fi.as_mut_ptr().cast(), 1);
        let fid = fi[0] as u32;
        let args = fi[4] as usize as *const c_void;
        let nargs = list_len(args);
        let mut src = if fid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT
            && nargs == 3
            && const_text_eq(list_nth(args, 2), "Etc/UTC")?
        {
            list_nth(args, 1)
        } else if fid == F_DATE_TRUNC_TEXT_TIMESTAMP && nargs == 2 {
            list_nth(args, 1)
        } else {
            return Ok(());
        };
        if node_kind(src) == 3 {
            let mut cfi = [0u64; 5];
            let _ = leaf_q(2, src, cfi.as_mut_ptr().cast(), 1);
            let cfid = cfi[0] as u32;
            let cargs = cfi[4] as usize as *const c_void;
            if cfid == F_TIMESTAMP_DATE {
                src = list_nth(cargs, 0);
            } else if cfid == F_TIMEZONE_TEXT_TIMESTAMPTZ
                && const_text_eq(list_nth(cargs, 0), "Etc/UTC")?
            {
                src = list_nth(cargs, 1);
            }
        }
        let unit_node = list_nth(args, 0);
        if node_kind(unit_node) == 2 {
            let mut uc = [0u64; 4];
            let _ = leaf_q(2, unit_node, uc.as_mut_ptr().cast(), 0);
            if uc[0] == 0 && (uc[1] as u32) == TEXTOID {
                let mut a = SiftPmLeafArgs::default();
                a.i[0] = 14;
                a.u[0] = uc[2];
                leaf_op(6, &mut a)?;
                let s = a.u[0] as usize as *mut c_char;
                // SAFETY: `s` and `stride_us` are valid.
                let ok = unsafe { sift_rs_date_trunc_unit(s, cstr_len(s), stride_us) };
                // SAFETY: `s` was palloc'd.
                unsafe { sift_host_free(s.cast()) };
                if ok {
                    out = src;
                }
            }
        }
        Ok(())
    });
    out
}

/* ---- 4. Fact, Distinct & Semi-Scope Helpers ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_compile_fact_source(
    p: *mut c_void,
    extra: *mut c_void,
    rel: *mut c_void,
) -> bool {
    let mut ok = false;
    super::pg_call(|| {
        let mut ga = SiftPmLeafArgs::default();
        ga.i[0] = 6;
        ga.p[0] = p;
        leaf_op(23, &mut ga)?;
        let groups = ga.u[0] as usize as *mut c_void;
        let mut pi = [0u64; 16];
        let _ = leaf_q(6, p, pi.as_mut_ptr().cast(), 0);
        if pi[2] != 0 {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 10;
            a.p[0] = p;
            a.p[1] = rel;
            leaf_op(23, &mut a)?;
        } else {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 7;
            a.p[0] = p;
            leaf_op(23, &mut a)?;
            if a.u[0] == 0 {
                return Ok(());
            }
        }
        let mut ca = SiftPmLeafArgs::default();
        ca.i[0] = 8;
        ca.p[0] = p;
        ca.p[1] = extra;
        ca.p[2] = groups;
        leaf_op(23, &mut ca)?;
        if ca.u[0] != 0 {
            ok = true;
            return Ok(());
        }
        let mut wi = [0u64; 11];
        let _ = leaf_q(6, p, wi.as_mut_ptr().cast(), 1);
        if wi[10] != AGG_REFUSE_WHERE {
            return Ok(());
        }
        let _ = leaf_q(6, p, ptr::null(), 2);
        leaf_op(23, &mut ca)?;
        ok = ca.u[0] != 0;
        Ok(())
    });
    ok
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_compile_fact(
    root: *mut c_void,
    fact: *mut c_void,
    out_rel: *mut c_void,
    ix: *mut c_void,
    extra: *mut c_void,
    spec: *mut c_void,
    scan_tlist: *mut *mut c_void,
) -> bool {
    let mut ok = false;
    super::pg_call(|| {
        let mut a = SiftPmLeafArgs {
            p: [
                root,
                fact,
                out_rel,
                ix,
                extra,
                spec,
                scan_tlist.cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ],
            u: [0; 8],
            i: [11, 0, 0, 0],
        };
        leaf_op(23, &mut a)?;
        ok = a.u[0] != 0;
        Ok(())
    });
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_distinct_paths(
    root: *mut c_void,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
) {
    super::pg_call(|| {
        let mut ri = [0u64; 5];
        let _ = leaf_q(4, root, ri.as_mut_ptr().cast(), 3);
        let q = ri[0] as usize as *const c_void;
        let mut qi = [0u64; 8];
        let _ = leaf_q(4, q, qi.as_mut_ptr().cast(), 0);
        let fl = qi[1];
        if (fl & 64) == 0
            || (fl & 2048) != 0
            || (fl & 1024) != 0
            || (fl & 8192) != 0
            || (fl & 32) != 0
            || (fl & 128) != 0
            || ri[4] == 0
        {
            return Ok(());
        }
        let mut sa = SiftPmLeafArgs::default();
        sa.i[0] = 12;
        sa.p[0] = root;
        sa.p[1] = output_rel;
        leaf_op(23, &mut sa)?;
        let mut keys: *mut c_void = ptr::null_mut();
        let dcl = qi[6] as usize as *const c_void;
        let tlist = qi[3] as usize as *mut c_void;
        for i in 0..list_len(dcl) {
            let mut ka = SiftPmLeafArgs::default();
            ka.i[0] = 13;
            ka.p[0] = list_nth(dcl, i);
            ka.p[1] = tlist;
            ka.p[2] = keys;
            leaf_op(23, &mut ka)?;
            keys = ka.p[2];
        }
        let mut ir = [0u64; 12];
        let _ = leaf_q(4, input_rel, ir.as_mut_ptr().cast(), 4);
        let call_paths = |sub: i64| -> Result<(), SiftError> {
            let mut pa = SiftPmLeafArgs::default();
            pa.i[0] = sub;
            pa.p[0] = root;
            pa.p[1] = input_rel;
            pa.p[2] = output_rel;
            pa.p[3] = keys;
            leaf_op(23, &mut pa)
        };
        if ir[9] == RELOPT_JOINREL {
            call_paths(14)?;
        } else {
            let mut sh = SiftPmLeafArgs::default();
            sh.i[0] = 9;
            sh.p[0] = root;
            sh.p[1] = input_rel;
            sh.p[2] = output_rel;
            leaf_op(23, &mut sh)?;
            if sh.u[0] == 0 {
                return Ok(());
            }
            if ir[5] != 0 && leaf_q(1, root, ir[10] as usize as *const c_void, 11) != 0 {
                call_paths(15)?;
            } else {
                call_paths(14)?;
                call_paths(16)?;
            }
        }
        Ok(())
    });
}

#[repr(C)]
struct DistinctScopeWalk {
    found: bool,
    in_sublink: c_int,
}

fn distinct_scope_ok(q: *const c_void) -> Result<bool, SiftError> {
    let mut qi = [0u64; 8];
    let _ = leaf_q(4, q, qi.as_mut_ptr().cast(), 0);
    let fl = qi[1];
    let fromlist = qi[7] as usize as *const c_void;
    let flen = list_len(fromlist);
    let joined = (fl & 8) != 0 || flen > 1 || (flen == 1 && node_kind(list_nth(fromlist, 0)) == 13);
    let bad = 2048 | 1024 | 8192 | 32 | 128 | 16 | 4096 | 256 | 1;
    if qi[0] != CMD_SELECT || (fl & 64) == 0 || (fl & bad) != 0 || !joined {
        return Ok(false);
    }
    let mut va = SiftPmLeafArgs::default();
    va.i[0] = 3;
    va.p[0] = qi[3] as usize as *mut c_void;
    leaf_op(23, &mut va)?;
    if va.u[0] != 0 {
        return Ok(false);
    }
    let rtable = qi[2] as usize as *const c_void;
    for i in 0..list_len(rtable) {
        let mut ri = [0u64; 7];
        let _ = leaf_q(4, list_nth(rtable, i), ri.as_mut_ptr().cast(), 1);
        // SAFETY: pure lookup.
        if ri[0] == RTE_RELATION && unsafe { sift_agg_rel_scannable(ri[1] as u32) } {
            return Ok(true);
        }
    }
    Ok(false)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_distinct_walker_node(
    n: *mut c_void,
    ctx: *mut c_void,
) -> bool {
    if n.is_null() || leaf_q(1, n, ptr::null(), 9) != 0 {
        return false;
    }
    let mut ret = false;
    super::pg_call(|| {
        // SAFETY: `ctx` points to `DistinctScopeWalk`.
        let w = unsafe { &mut *ctx.cast::<DistinctScopeWalk>() };
        let k = node_kind(n);
        if k == 12 {
            let delta = i32::from(leaf_q(2, n, ptr::null(), 9) != 0);
            w.in_sublink += delta;
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 1;
            a.p[0] = n;
            a.p[1] = ctx;
            let r = leaf_op(23, &mut a);
            w.in_sublink -= delta;
            r?;
            ret = a.u[0] != 0;
            return Ok(());
        }
        if k != 11 {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 1;
            a.p[0] = n;
            a.p[1] = ctx;
            leaf_op(23, &mut a)?;
            ret = a.u[0] != 0;
            return Ok(());
        }
        if w.in_sublink == 0 && distinct_scope_ok(n)? {
            w.found = true;
            let mut qi = [0u64; 8];
            let _ = leaf_q(4, n, qi.as_mut_ptr().cast(), 0);
            let mut cpy = SiftPmLeafArgs::default();
            cpy.i[0] = 9;
            cpy.p[0] = qi[6] as usize as *mut c_void;
            leaf_op(20, &mut cpy)?;
            let _ = leaf_q(5, n, cpy.u[0] as usize as *const c_void, 6);
        }
        let mut qi = [0u64; 8];
        let _ = leaf_q(4, n, qi.as_mut_ptr().cast(), 0);
        let ctes = qi[4] as usize as *const c_void;
        for i in 0..list_len(ctes) {
            let mut ci = [0u64; 5];
            let _ = leaf_q(4, list_nth(ctes, i), ci.as_mut_ptr().cast(), 5);
            let saved = w.in_sublink;
            w.in_sublink = 0;
            // SAFETY: recursive walk.
            let _ =
                unsafe { sift_rs_plan_distinct_walker_node(ci[4] as usize as *mut c_void, ctx) };
            w.in_sublink = saved;
        }
        let rtable = qi[2] as usize as *const c_void;
        for i in 0..list_len(rtable) {
            let mut ri = [0u64; 7];
            let _ = leaf_q(4, list_nth(rtable, i), ri.as_mut_ptr().cast(), 1);
            if ri[0] == RTE_SUBQUERY && (ri[2] & 8) == 0 {
                let saved = w.in_sublink;
                w.in_sublink = 0;
                // SAFETY: recursive walk.
                let _ = unsafe {
                    sift_rs_plan_distinct_walker_node(ri[6] as usize as *mut c_void, ctx)
                };
                w.in_sublink = saved;
            }
        }
        ret = super::walk_ast_sub(2, n, ctx)?;
        Ok(())
    });
    ret
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_distinct_semi_scope(q: *mut c_void) -> bool {
    if q.is_null() {
        return false;
    }
    let mut qi = [0u64; 8];
    let _ = leaf_q(4, q, qi.as_mut_ptr().cast(), 0);
    if qi[0] != CMD_SELECT {
        return false;
    }
    let mut w = DistinctScopeWalk {
        found: false,
        in_sublink: 0,
    };
    // SAFETY: `q` and `&mut w` are valid.
    let _ = unsafe { sift_rs_plan_distinct_walker_node(q, (&raw mut w).cast()) };
    w.found
}
