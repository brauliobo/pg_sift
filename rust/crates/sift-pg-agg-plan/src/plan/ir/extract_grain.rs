use crate::c::sift_host_free;
use crate::ile::keys_src::sift_agg_rel_scannable;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::pg::planner::Request;
use crate::plan::bridge::support::{
    agg_plan_fields, agg_plan_seed_fields, allow_batches, const_fields, cte_fields,
    func_expr_fields, group_by_distinct, list_len, list_nth, node_kind, pg_str_eq_ci,
    planner_fields, query_fields, range_table_fields, relation_fields, rte_inherits,
    starts_with_const, strip_relabel_node, sublink_is_any_or_exists, var_fields,
};
use crate::plan::ir::extract::*;
use crate::plan::join::pg::u64_p;
use crate::plan::pb::exports::join::sift_agg_utc_zone;
use crate::plan::qual::normalize::{
    SiftRsCalendarGrainStepArgs, sift_rs_calendar_grain_step, sift_rs_calendar_grain_unit,
    sift_rs_date_trunc_unit,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::{DATEOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_base::pg::ast::list_iter_ptr;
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
    args: *const sift_abi::PgNode,
    is_field: bool,
) -> Result<Option<(i32, i32)>, SiftError> {
    unsafe {
        let Some(datum) = crate::plan::bridge::support::text_const_datum(list_nth(args, 0)) else {
            return Ok(None);
        };
        let a = sift_pg_base::req!(planner::TextDatumGetCstring70; value0: datum).run()?;
        let name = a.arg0.cast::<c_char>();
        let (mut keep, mut stays) = (0i32, 0i32);
        let ok = sift_rs_calendar_grain_unit(is_field, name, cstr_len(name), &mut keep, &mut stays);
        sift_host_free(name);
        Ok(ok.then_some((keep, stays)))
    }
}
fn grain_chain_of(n: *const sift_abi::PgNode, relid: u32) -> Result<Option<GrainChain>, SiftError> {
    let n = strip_relabel_node(n);
    if n.is_null() {
        return Ok(None);
    }
    let k = node_kind(n);
    if k == 3 {
        let mut fi = [0u64; 5];
        let _ = func_expr_fields(n, fi.as_mut_ptr().cast());
        let fid = fi[0] as u32;
        let args = fi[4] as usize as *const sift_abi::PgList;
        let nargs = list_len(args.cast());
        if nargs == 0 {
            return Ok(None);
        }
        let mut arg = list_nth(args.cast(), nargs - 1);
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
                let Some((kp, st)) = grain_unit_from_const(args.cast(), false)? else {
                    return Ok(None);
                };
                own.keep = kp;
                own.stays = st;
            }
            F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT => {
                if nargs < 3 {
                    return Ok(None);
                }
                arg = list_nth(args.cast(), 1);
                in_clock = PG_CK_UTC;
                own.clock = PG_CK_UTC;
                if !unsafe { sift_agg_utc_zone(list_nth(args.cast(), 2).cast()) } {
                    return Ok(None);
                }
                let Some((kp, st)) = grain_unit_from_const(args.cast(), false)? else {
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
                let Some((kp, st)) = grain_unit_from_const(args.cast(), true)? else {
                    return Ok(None);
                };
                own.keep = kp;
                own.stays = st;
            }
            F_TIMEZONE_TEXT_TIMESTAMPTZ => {
                in_clock = PG_CK_UTC;
                own.clock = PG_CK_PLAIN;
                if nargs != 2 || !unsafe { sift_agg_utc_zone(list_nth(args.cast(), 0).cast()) } {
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
        let ok = sift_rs_calendar_grain_step(SiftRsCalendarGrainStepArgs {
            in_clock,
            own_clock: own.clock,
            own_keep: own.keep,
            own_stays: own.stays,
            arg_clock: inner.clock,
            arg_keep: inner.keep,
            arg_stays: inner.stays,
            out_clock: &mut out.clock,
            out_keep: &mut out.keep,
            out_stays: &mut out.stays,
        });
        return Ok(ok.then_some(out));
    }
    if k != 1 {
        return Ok(None);
    }
    let mut vi = [0u64; 6];
    let _ = var_fields(n, vi.as_mut_ptr().cast());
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
pub unsafe extern "C" fn sift_rs_plan_grain_walker_node(n: *mut c_void, ctx: *mut c_void) -> bool {
    if n.is_null() {
        return false;
    }
    let mut stop = false;
    crate::plan::bridge::support::pg_call(|| {
        let c = unsafe { &mut *ctx.cast::<GrainWalkCtx>() };
        if let Some(ch) = grain_chain_of(n.cast_const().cast(), c.relid)? {
            c.keep &= ch.keep;
            c.any = true;
            stop = c.keep == 0;
            return Ok(());
        }
        if node_kind(n.cast_const().cast()) == 1 {
            c.keep = 0;
            stop = true;
            return Ok(());
        }
        stop = crate::plan::bridge::support::walk_ast_sub(0, n.cast(), ctx.cast())?;
        Ok(())
    });
    stop
}
pub unsafe extern "C" fn sift_agg_calendar_grains(e: *const c_void, relid: u32) -> c_int {
    let mut c = GrainWalkCtx {
        relid,
        keep: ALL_CELLS,
        any: false,
    };
    let _ = unsafe { sift_rs_plan_grain_walker_node(e.cast_mut(), (&raw mut c).cast()) };
    if c.any { c.keep } else { 0 }
}
fn const_text_eq(node: *const sift_abi::PgNode, expected: &str) -> Result<bool, SiftError> {
    if node_kind(node) != 2 {
        return Ok(false);
    }
    let mut c = [0u64; 4];
    let _ = const_fields(node, c.as_mut_ptr().cast());
    if c[0] != 0 || (c[1] as u32) != TEXTOID {
        return Ok(false);
    }
    let a = sift_pg_base::req!(planner::TextDatumGetCstring; value0: c[2]).run()?;
    let s = a.value0 as usize as *mut c_char;
    let ok = pg_str_eq_ci(s, expected);
    unsafe { sift_host_free(s) };
    Ok(ok)
}
pub unsafe extern "C" fn sift_agg_date_trunc_unit(
    node: *const c_void,
    stride_us: *mut i64,
) -> bool {
    unsafe {
        if node_kind(node.cast()) != 2 {
            return false;
        }
        let mut c = [0u64; 4];
        let _ = const_fields(node.cast(), c.as_mut_ptr().cast());
        if c[0] != 0 || (c[1] as u32) != TEXTOID {
            return false;
        }
        let mut ok = false;
        crate::plan::bridge::support::pg_call(|| {
            let a = sift_pg_base::req!(planner::TextDatumGetCstring; value0: c[2]).run()?;
            let s = a.value0 as usize as *mut c_char;
            ok = sift_rs_date_trunc_unit(s, cstr_len(s), stride_us);
            sift_host_free(s);
            Ok(())
        });
        ok
    }
}
pub unsafe extern "C" fn sift_agg_date_trunc_source(
    expr: *const c_void,
    stride_us: *mut i64,
) -> *const c_void {
    unsafe {
        if node_kind(expr.cast()) != 3 {
            return ptr::null();
        }
        let mut out: *const sift_abi::PgNode = ptr::null();
        crate::plan::bridge::support::pg_call(|| {
            let mut fi = [0u64; 5];
            let _ = func_expr_fields(expr.cast(), fi.as_mut_ptr().cast());
            let fid = fi[0] as u32;
            let args = fi[4] as usize as *const PgList;
            let nargs = list_len(args.cast());
            let mut src = if fid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT
                && nargs == 3
                && const_text_eq(list_nth(args.cast(), 2), "Etc/UTC")?
            {
                list_nth(args.cast(), 1)
            } else if fid == F_DATE_TRUNC_TEXT_TIMESTAMP && nargs == 2 {
                list_nth(args.cast(), 1)
            } else {
                return Ok(());
            };
            if node_kind(src) == 3 {
                let mut cfi = [0u64; 5];
                let _ = func_expr_fields(src, cfi.as_mut_ptr().cast());
                let cfid = cfi[0] as u32;
                let cargs = cfi[4] as usize as *const PgList;
                if cfid == F_TIMESTAMP_DATE {
                    src = list_nth(cargs.cast(), 0);
                } else if cfid == F_TIMEZONE_TEXT_TIMESTAMPTZ
                    && const_text_eq(list_nth(cargs.cast(), 0), "Etc/UTC")?
                {
                    src = list_nth(cargs.cast(), 1);
                }
            }
            let unit_node = list_nth(args.cast(), 0);
            if node_kind(unit_node) == 2 {
                let mut uc = [0u64; 4];
                let _ = const_fields(unit_node, uc.as_mut_ptr().cast());
                if uc[0] == 0 && (uc[1] as u32) == TEXTOID {
                    let a =
                        sift_pg_base::req!(planner::TextDatumGetCstring; value0: uc[2]).run()?;
                    let s = a.value0 as usize as *mut c_char;
                    let ok = sift_rs_date_trunc_unit(s, cstr_len(s), stride_us);
                    sift_host_free(s);
                    if ok {
                        out = src;
                    }
                }
            }
            Ok(())
        });
        out.cast()
    }
}
/* ---- 4. Fact, Distinct & Semi-Scope Helpers ---- */
pub unsafe extern "C" fn sift_agg_compile_fact_source(
    p: *mut c_void,
    extra: *mut c_void,
    rel: *mut c_void,
) -> bool {
    let mut ok = false;
    crate::plan::bridge::support::pg_call(|| {
        let groups = planner::pg_try(|| unsafe {
            crate::plan::pb::exports::sift_agg_group_exprs_of(
                (*(p as *const crate::plan::abi::rewrite::CAggPlan))
                    .root
                    .cast(),
            )
        })?;
        let mut pi = [0u64; 16];
        let _ = agg_plan_fields(p.cast_const().cast(), pi.as_mut_ptr().cast());
        if pi[2] != 0 {
            planner::pg_try(|| unsafe {
                crate::plan::cte::exports::sift_agg_plan_index(p.cast(), rel.cast())
            })?;
        } else {
            let relid = unsafe { (*(p as *const crate::plan::abi::rewrite::CAggPlan)).relid };
            if !planner::pg_try(|| unsafe {
                crate::plan::cte::exports::sift_agg_plan_table(p.cast(), relid)
            })? {
                return Ok(());
            }
        }
        if planner::pg_try(|| unsafe {
            crate::plan::rewrites::plan::sift_agg_compile_on(p.cast(), extra.cast(), groups.cast())
        })? {
            ok = true;
            return Ok(());
        }
        let mut wi = [0u64; 11];
        let _ = agg_plan_seed_fields(p.cast_const().cast(), wi.as_mut_ptr().cast());
        if wi[10] != AGG_REFUSE_WHERE {
            return Ok(());
        }
        let _ = allow_batches(p.cast_const().cast());
        ok = planner::pg_try(|| unsafe {
            crate::plan::rewrites::plan::sift_agg_compile_on(p.cast(), extra.cast(), groups.cast())
        })?;
        Ok(())
    });
    ok
}
pub unsafe extern "C" fn sift_agg_compile_fact(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut c_void,
    out_rel: *mut c_void,
    ix: *mut c_void,
    extra: *mut c_void,
    spec: *mut c_void,
    scan_tlist: *mut *mut PgList,
) -> bool {
    let mut ok = false;
    crate::plan::bridge::support::pg_call(|| {
        let mut a = planner::AggSourceOpen {
            arg0: root.cast(),
            arg1: fact.cast(),
            arg2: out_rel.cast(),
            arg3: ix.cast(),
            arg4: extra.cast(),
            arg5: spec.cast(),
            arg6: scan_tlist.cast(),
            ..Default::default()
        };
        a.execute()?;
        ok = a.value0 != 0;
        Ok(())
    });
    ok
}
pub(crate) fn distinct_paths_impl(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
) -> Result<(), SiftError> {
    let mut ri = [ptr::null_mut::<sift_abi::PgNode>(); 5];
    let _ = planner_fields(root.cast(), ri.as_mut_ptr().cast());
    let q = ri[0].cast_const();
    let mut qi = [ptr::null_mut::<PgList>(); 8];
    let _ = query_fields(q.cast(), qi.as_mut_ptr().cast());
    let fl = u64_p(qi[1]);
    if (fl & 64) == 0
        || (fl & 2048) != 0
        || (fl & 1024) != 0
        || (fl & 8192) != 0
        || (fl & 32) != 0
        || (fl & 128) != 0
        || ri[4].is_null()
    {
        return Ok(());
    }
    planner::pg_try(|| unsafe {
        crate::plan::rewrites::path_build::sift_agg_stage_target(root.cast(), 5, output_rel.cast())
    })?;
    let mut keys: *mut sift_abi::PgNode = ptr::null_mut();
    let dcl = qi[6].cast_const();
    let tlist = qi[3].cast::<c_void>();
    for i_item in unsafe { list_iter_ptr::<sift_abi::PgNode>(dcl.cast()) } {
        keys = planner::pg_try(|| unsafe {
            let expr =
                sift_pg_base::pg::server::get_sortgroupclause_expr(i_item.cast(), tlist.cast());
            sift_pg_base::pg::server::lappend(keys.cast(), expr.cast()).cast()
        })?;
    }
    let mut ir = [ptr::null_mut::<sift_abi::PgNode>(); 12];
    let _ = relation_fields(input_rel.cast(), ir.as_mut_ptr().cast());
    let call_paths = |sub: i64| -> Result<(), SiftError> {
        planner::pg_try(|| unsafe {
            match sub {
                14 => crate::plan::join::plan::lookup::sift_agg_lookup_paths(
                    root.cast(),
                    input_rel.cast(),
                    output_rel.cast(),
                    ptr::null_mut(),
                    keys.cast(),
                ),
                15 => crate::plan::rewrites::partition::sift_agg_partition_paths(
                    root.cast(),
                    input_rel.cast(),
                    output_rel.cast(),
                    ptr::null_mut(),
                    keys.cast(),
                ),
                16 => crate::plan::rewrites::plan::sift_agg_scan_paths(
                    root.cast(),
                    input_rel.cast(),
                    output_rel.cast(),
                    ptr::null_mut(),
                    keys.cast(),
                ),
                _ => unreachable!(),
            }
        })
    };
    if u64_p(ir[9]) == RELOPT_JOINREL {
        call_paths(14)?;
    } else {
        if !planner::pg_try(|| unsafe {
            crate::plan::pb::exports::sift_agg_plan_shape(
                root.cast(),
                input_rel.cast(),
                output_rel.cast(),
            )
        })? {
            return Ok(());
        }
        if !ir[5].is_null() && rte_inherits(root.cast(), ir[10].cast_const().cast()) != 0 {
            call_paths(15)?;
        } else {
            call_paths(14)?;
            call_paths(16)?;
        }
    }
    Ok(())
}
#[repr(C)]
struct DistinctScopeWalk {
    found: bool,
    in_sublink: c_int,
}
fn distinct_scope_ok(q: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let mut qi = [ptr::null_mut::<PgList>(); 8];
    let _ = query_fields(q, qi.as_mut_ptr().cast());
    let fl = u64_p(qi[1]);
    let fromlist = qi[7].cast_const();
    let flen = list_len(fromlist.cast());
    let joined =
        (fl & 8) != 0 || flen > 1 || (flen == 1 && node_kind(list_nth(fromlist.cast(), 0)) == 13);
    let bad = 2048 | 1024 | 8192 | 32 | 128 | 16 | 4096 | 256 | 1;
    if u64_p(qi[0]) != CMD_SELECT || (fl & 64) == 0 || (fl & bad) != 0 || !joined {
        return Ok(false);
    }
    if planner::pg_try(|| unsafe {
        sift_pg_base::pg::server::contain_volatile_functions(qi[3].cast())
    })? {
        return Ok(false);
    }
    let rtable = qi[2].cast_const();
    for i_item in unsafe { list_iter_ptr::<sift_abi::PgNode>(rtable.cast()) } {
        let mut ri = [0u64; 7];
        let _ = range_table_fields(i_item, ri.as_mut_ptr().cast());
        if ri[0] == RTE_RELATION && unsafe { sift_agg_rel_scannable(ri[1] as u32) } {
            return Ok(true);
        }
    }
    Ok(false)
}
pub unsafe extern "C" fn sift_rs_plan_distinct_walker_node(
    n: *mut c_void,
    ctx: *mut c_void,
) -> bool {
    unsafe {
        if n.is_null() || starts_with_const(n.cast_const().cast()) != 0 {
            return false;
        }
        let mut ret = false;
        crate::plan::bridge::support::pg_call(|| {
            let w = &mut *ctx.cast::<DistinctScopeWalk>();
            let k = node_kind(n.cast_const().cast());
            if k == 12 {
                let delta = i32::from(sublink_is_any_or_exists(n.cast_const().cast()) != 0);
                w.in_sublink += delta;
                let mut a = planner::ExpressionTreeWalker231 {
                    arg0: n.cast(),
                    arg1: ctx.cast(),
                    ..Default::default()
                };
                let r = a.execute();
                w.in_sublink -= delta;
                r?;
                ret = a.value0 != 0;
                return Ok(());
            }
            if k != 11 {
                let a = sift_pg_base::req!(planner::ExpressionTreeWalker231; arg0: n.cast(), arg1: ctx.cast()).run()?;
                ret = a.value0 != 0;
                return Ok(());
            }
            if w.in_sublink == 0 && distinct_scope_ok(n.cast_const().cast())? {
                w.found = true;
                let mut qi = [ptr::null_mut::<sift_abi::PgNode>(); 8];
                let _ = query_fields(n.cast_const().cast(), qi.as_mut_ptr().cast());
                let cpy = planner::copy_object(qi[6].cast())?;
                let _ = group_by_distinct(n.cast_const().cast(), cpy.cast_const());
            }
            let mut qi = [ptr::null_mut::<PgList>(); 8];
            let _ = query_fields(n.cast_const().cast(), qi.as_mut_ptr().cast());
            let ctes = qi[4].cast_const();
            for i_item in list_iter_ptr::<sift_abi::PgNode>(ctes.cast()) {
                let mut ci = [ptr::null_mut::<sift_abi::PgNode>(); 5];
                let _ = cte_fields(i_item, ci.as_mut_ptr().cast());
                let saved = w.in_sublink;
                w.in_sublink = 0;
                let _ = sift_rs_plan_distinct_walker_node(ci[4].cast(), ctx);
                w.in_sublink = saved;
            }
            let rtable = qi[2].cast_const();
            for i_item in list_iter_ptr::<sift_abi::PgNode>(rtable.cast()) {
                let mut ri = [0u64; 7];
                let _ = range_table_fields(i_item, ri.as_mut_ptr().cast());
                if ri[0] == RTE_SUBQUERY && (ri[2] & 8) == 0 {
                    let saved = w.in_sublink;
                    w.in_sublink = 0;
                    let _ = sift_rs_plan_distinct_walker_node(
                        (ri[6] as usize as *mut sift_abi::PgNode).cast(),
                        ctx,
                    );
                    w.in_sublink = saved;
                }
            }
            ret = crate::plan::bridge::support::walk_ast_sub(2, n.cast(), ctx.cast())?;
            Ok(())
        });
        ret
    }
}
pub unsafe extern "C" fn sift_agg_distinct_semi_scope(q: *mut c_void) -> bool {
    if q.is_null() {
        return false;
    }
    let mut qi = [0u64; 8];
    let _ = query_fields(q.cast_const().cast(), qi.as_mut_ptr().cast());
    if qi[0] != CMD_SELECT {
        return false;
    }
    let mut w = DistinctScopeWalk {
        found: false,
        in_sublink: 0,
    };
    let _ = unsafe { sift_rs_plan_distinct_walker_node(q, (&raw mut w).cast()) };
    w.found
}
