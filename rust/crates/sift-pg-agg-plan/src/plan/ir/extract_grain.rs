use crate::c::sift_host_free;
use crate::ile::keys_src::rel_scannable_impl;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::support::{
    agg_plan_fields, agg_plan_seed_fields, allow_batches, group_by_distinct, pg_str_eq_ci, strip_relabel_node,
    text_const_datum,
};
use crate::plan::ir::extract::*;
use crate::plan::pb::exports::join::sift_agg_utc_zone;
use crate::plan::qual::normalize::{
    SiftRsCalendarGrainStepArgs, sift_rs_calendar_grain_step, sift_rs_calendar_grain_unit, sift_rs_date_trunc_unit,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::{DATEOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as pg_sys;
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
fn grain_unit_from_const(args: PgListRef<'_, pg_sys::Node>, is_field: bool) -> Result<Option<(i32, i32)>, SiftError> {
    let Some(datum) = args.get(0).and_then(text_const_datum) else {
        return Ok(None);
    };
    unsafe {
        let mut name_p = ptr::null_mut();
        planner::call_host(|e| planner::sift_pg_plan_text_datum_get_cstring_7_0(&raw mut name_p, datum, e))?;
        let name = name_p.cast::<c_char>();
        let (mut keep, mut stays) = (0i32, 0i32);
        let ok = sift_rs_calendar_grain_unit(is_field, name, cstr_len(name), &mut keep, &mut stays);
        sift_host_free(name);
        Ok(ok.then_some((keep, stays)))
    }
}
fn grain_chain_of(n: PgRef<'_, pg_sys::Node>, relid: u32) -> Result<Option<GrainChain>, SiftError> {
    let n = strip_relabel_node(n);
    if let Some(fe) = n.cast::<pg_sys::FuncExpr>() {
        let fid = fe.funcid();
        let args = fe.args();
        let nargs = args.len();
        if nargs == 0 {
            return Ok(None);
        }
        let mut arg = args.get(nargs - 1);
        let in_clock;
        let mut own = GrainChain { clock: PG_CK_PLAIN, keep: 0, stays: ALL_CELLS };
        match fid {
            F_DATE_TRUNC_TEXT_TIMESTAMP | F_DATE_TRUNC_TEXT_TIMESTAMPTZ => {
                in_clock = if fid == F_DATE_TRUNC_TEXT_TIMESTAMP { PG_CK_PLAIN } else { PG_CK_LOCAL };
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
                arg = args.get(1);
                in_clock = PG_CK_UTC;
                own.clock = PG_CK_UTC;
                let Some(tz) = args.get(2) else {
                    return Ok(None);
                };
                if !unsafe { sift_agg_utc_zone(tz.as_ptr().cast()) } {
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
                in_clock = if matches!(fid, F_EXTRACT_TEXT_TIMESTAMPTZ | F_DATE_PART_TEXT_TIMESTAMPTZ) {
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
                let Some(tz) = (nargs == 2).then(|| args.get(0)).flatten() else {
                    return Ok(None);
                };
                if !unsafe { sift_agg_utc_zone(tz.as_ptr().cast()) } {
                    return Ok(None);
                }
            }
            F_TIMESTAMP_DATE | F_TIMESTAMPTZ_DATE => {
                in_clock = PG_CK_PLAIN;
                own.clock = if fid == F_TIMESTAMP_DATE { PG_CK_PLAIN } else { PG_CK_LOCAL };
            }
            F_DATE_TIMESTAMP | F_DATE_TIMESTAMPTZ => {
                in_clock = if fid == F_DATE_TIMESTAMP { PG_CK_PLAIN } else { PG_CK_LOCAL };
                own.clock = PG_CK_PLAIN;
                own.keep = SIFT_AGG_CELL_DAY;
            }
            _ => return Ok(None),
        }
        let Some(inner) = arg.and_then(|a| grain_chain_of(a, relid).transpose()).transpose()? else {
            return Ok(None);
        };
        let mut out = GrainChain { clock: 0, keep: 0, stays: 0 };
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
    let Some(var) = n.cast::<pg_sys::Var>() else {
        return Ok(None);
    };
    let vartype = var.vartype();
    if var.varno() as u32 != relid
        || var.varlevelsup() != 0
        || !matches!(vartype, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
    {
        return Ok(None);
    }
    Ok(Some(GrainChain {
        clock: if vartype == TIMESTAMPTZOID { PG_CK_UTC } else { PG_CK_PLAIN },
        keep: 0,
        stays: ALL_CELLS,
    }))
}
pub unsafe extern "C" fn sift_rs_plan_grain_walker_node(n: *mut c_void, ctx: *mut c_void) -> bool {
    let Some(node) = (unsafe { PgRef::<pg_sys::Node>::from_raw(n.cast()) }) else {
        return false;
    };
    let mut stop = false;
    crate::plan::bridge::support::pg_call(|| {
        let c = unsafe { &mut *ctx.cast::<GrainWalkCtx>() };
        if let Some(ch) = grain_chain_of(node, c.relid)? {
            c.keep &= ch.keep;
            c.any = true;
            stop = c.keep == 0;
            return Ok(());
        }
        if node.cast::<pg_sys::Var>().is_some() {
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
    let mut c = GrainWalkCtx { relid, keep: ALL_CELLS, any: false };
    let _ = unsafe { sift_rs_plan_grain_walker_node(e.cast_mut(), (&raw mut c).cast()) };
    if c.any { c.keep } else { 0 }
}
fn const_text_eq(node: PgRef<'_, pg_sys::Node>, expected: &str) -> Result<bool, SiftError> {
    let Some(datum) = text_const_datum(node) else {
        return Ok(false);
    };
    let s = planner::text_datum_get_cstring(datum)?;
    let ok = !s.is_null() && pg_str_eq_ci(unsafe { CStr::from_ptr(s) }, expected);
    unsafe { sift_host_free(s) };
    Ok(ok)
}
pub unsafe extern "C" fn sift_agg_date_trunc_unit(node: *const c_void, stride_us: *mut i64) -> bool {
    unsafe {
        let Some(datum) = PgRef::<pg_sys::Node>::from_raw(node.cast()).and_then(text_const_datum) else {
            return false;
        };
        let mut ok = false;
        crate::plan::bridge::support::pg_call(|| {
            let s = planner::text_datum_get_cstring(datum)?;
            ok = sift_rs_date_trunc_unit(s, cstr_len(s), stride_us);
            sift_host_free(s);
            Ok(())
        });
        ok
    }
}
pub unsafe extern "C" fn sift_agg_date_trunc_source(expr: *const c_void, stride_us: *mut i64) -> *const c_void {
    unsafe {
        let Some(fe) = PgRef::<pg_sys::Node>::from_raw(expr.cast()).and_then(PgRef::cast::<pg_sys::FuncExpr>) else {
            return ptr::null();
        };
        let mut out: *const pg_sys::Node = ptr::null();
        crate::plan::bridge::support::pg_call(|| {
            let fid = fe.funcid();
            let args = fe.args();
            let nargs = args.len();
            let mut src = if fid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT
                && nargs == 3
                && args.get(2).is_some_and(|tz| const_text_eq(tz, "Etc/UTC").unwrap_or(false))
            {
                args.get(1)
            } else if fid == F_DATE_TRUNC_TEXT_TIMESTAMP && nargs == 2 {
                args.get(1)
            } else {
                return Ok(());
            };
            if let Some(cfe) = src.and_then(PgRef::cast::<pg_sys::FuncExpr>) {
                let cfid = cfe.funcid();
                let cargs = cfe.args();
                if cfid == F_TIMESTAMP_DATE {
                    src = cargs.get(0);
                } else if cfid == F_TIMEZONE_TEXT_TIMESTAMPTZ
                    && let Some(tz) = cargs.get(0)
                    && const_text_eq(tz, "Etc/UTC")?
                {
                    src = cargs.get(1);
                }
            }
            if let Some(datum) = args.get(0).and_then(text_const_datum) {
                let s = planner::text_datum_get_cstring(datum)?;
                let ok = sift_rs_date_trunc_unit(s, cstr_len(s), stride_us);
                sift_host_free(s);
                if ok {
                    out = src.map_or(ptr::null(), |n| n.as_ptr().cast_const());
                }
            }
            Ok(())
        });
        out.cast()
    }
}
/* ---- 4. Fact, Distinct & Semi-Scope Helpers ---- */
pub unsafe extern "C" fn sift_agg_compile_fact_source(p: *mut c_void, extra: *mut c_void, rel: *mut c_void) -> bool {
    let mut ok = false;
    crate::plan::bridge::support::pg_call(|| {
        let groups = planner::pg_try(|| unsafe {
            crate::plan::pb::exports::sift_agg_group_exprs_of(
                (*(p as *const crate::plan::abi::rewrite::CAggPlan)).root.cast(),
            )
        })?;
        let mut pi = [0u64; 16];
        let _ = agg_plan_fields(p.cast_const().cast(), pi.as_mut_ptr().cast());
        if pi[2] != 0 {
            planner::pg_try(|| unsafe { crate::plan::cte::exports::sift_agg_plan_index(p.cast(), rel.cast()) })?;
        } else {
            let relid = unsafe { (*(p as *const crate::plan::abi::rewrite::CAggPlan)).relid };
            if !planner::pg_try(|| unsafe { crate::plan::cte::exports::sift_agg_plan_table(p.cast(), relid) })? {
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
        let (mut a5, mut a6, mut v0) = (spec.cast(), scan_tlist.cast(), 0);
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_agg_source_open(
                root.cast(),
                fact.cast(),
                out_rel.cast(),
                ix.cast(),
                extra.cast(),
                &raw mut a5,
                &raw mut a6,
                &raw mut v0,
                e,
            )
        })?;
        ok = v0 != 0;
        Ok(())
    });
    ok
}
pub(crate) fn distinct_paths_impl(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
) -> Result<(), SiftError> {
    let Some(root_ref) = (unsafe { PgRef::<pg_sys::PlannerInfo>::from_raw(root.cast()) }) else {
        return Ok(());
    };
    let Some(q) = root_ref.parse() else {
        return Ok(());
    };
    if q.distinct_clause().is_empty()
        || q.has_distinct_on()
        || q.has_aggs()
        || !q.group_clause().is_empty()
        || !q.grouping_sets().is_empty()
        || q.having_qual().is_some()
        || root_ref.upper_targets()[pg_sys::UpperRelationKind::UPPERREL_DISTINCT.0 as usize].is_null()
    {
        return Ok(());
    }
    planner::pg_try(|| unsafe {
        crate::plan::rewrites::path_build::sift_agg_stage_target(root.cast(), 5, output_rel.cast())
    })?;
    let mut keys: *mut sift_abi::PgNode = ptr::null_mut();
    let tlist = q.target_list().as_ptr();
    for item in q.distinct_clause().iter().flatten() {
        keys = planner::pg_try(|| unsafe {
            let expr = sift_pg_base::pg::server::get_sortgroupclause_expr(item.as_ptr().cast(), tlist.cast());
            sift_pg_base::pg::server::lappend(keys.cast(), expr.cast()).cast()
        })?;
    }
    let Some(in_rel) = (unsafe { PgRef::<pg_sys::RelOptInfo>::from_raw(input_rel.cast()) }) else {
        return Ok(());
    };
    let call_paths = |sub: u8| -> Result<(), SiftError> {
        let (r, i, o, k) = (root.cast(), input_rel.cast(), output_rel.cast(), keys.cast());
        planner::pg_try(|| unsafe {
            match sub {
                0 => crate::plan::join::plan::lookup::sift_agg_lookup_paths(r, i, o, ptr::null_mut(), k),
                1 => crate::plan::rewrites::partition::sift_agg_partition_paths(r, i, o, ptr::null_mut(), k),
                _ => crate::plan::rewrites::plan::sift_agg_scan_paths(r, i, o, ptr::null_mut(), k),
            }
        })
    };
    if in_rel.reloptkind() == pg_sys::RelOptKind::RELOPT_JOINREL {
        call_paths(0)?;
    } else {
        if !planner::pg_try(|| unsafe {
            crate::plan::pb::exports::sift_agg_plan_shape(root.cast(), input_rel.cast(), output_rel.cast())
        })? {
            return Ok(());
        }
        if !in_rel.part_scheme().is_null() && root_ref.rte(in_rel.relid()).is_some_and(|r| r.inh()) {
            call_paths(1)?;
        } else {
            call_paths(0)?;
            call_paths(2)?;
        }
    }
    Ok(())
}
#[repr(C)]
struct DistinctScopeWalk {
    found: bool,
    in_sublink: c_int,
}
fn distinct_scope_ok(q: PgRef<'_, pg_sys::Query>) -> Result<bool, SiftError> {
    let fromlist = q.jointree().map_or(PgListRef::NIL, PgRef::fromlist);
    let flen = fromlist.len();
    let joined = q.has_sub_links()
        || flen > 1
        || (flen == 1 && fromlist.get(0).is_some_and(|n| n.tag() == pg_sys::NodeTag::T_JoinExpr));
    if u64::from(q.command_type().0) != CMD_SELECT
        || q.distinct_clause().is_empty()
        || q.has_distinct_on()
        || q.has_aggs()
        || !q.group_clause().is_empty()
        || !q.grouping_sets().is_empty()
        || q.having_qual().is_some()
        || q.has_window_funcs()
        || q.has_target_srfs()
        || q.set_operations().is_some()
        || !q.row_marks().is_empty()
        || !joined
    {
        return Ok(false);
    }
    if planner::pg_try(|| unsafe {
        sift_pg_base::pg::server::contain_volatile_functions(q.target_list().as_ptr().cast())
    })? {
        return Ok(false);
    }
    for rte in q.rtable().of::<pg_sys::RangeTblEntry>() {
        if rte.rtekind() == pg_sys::RTEKind::RTE_RELATION && rel_scannable_impl(rte.relid())? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub unsafe extern "C" fn sift_rs_plan_distinct_walker_node(n: *mut c_void, ctx: *mut c_void) -> bool {
    unsafe {
        let Some(node) = PgRef::<pg_sys::Node>::from_raw(n.cast()) else {
            return false;
        };
        if node.list().and_then(|l| l.get(0)).is_some_and(|e| e.cast::<pg_sys::Const>().is_some()) {
            return false;
        }
        let mut ret = false;
        crate::plan::bridge::support::pg_call(|| {
            let w = &mut *ctx.cast::<DistinctScopeWalk>();
            if let Some(sl) = node.cast::<pg_sys::SubLink>() {
                let delta = i32::from(matches!(
                    sl.sub_link_type(),
                    pg_sys::SubLinkType::ANY_SUBLINK | pg_sys::SubLinkType::EXISTS_SUBLINK
                ));
                w.in_sublink += delta;
                let r = planner::expr_tree_walker_23_1(n.cast(), ctx.cast());
                w.in_sublink -= delta;
                ret = r?;
                return Ok(());
            }
            let Some(q) = node.cast::<pg_sys::Query>() else {
                ret = planner::expr_tree_walker_23_1(n.cast(), ctx.cast())?;
                return Ok(());
            };
            if w.in_sublink == 0 && distinct_scope_ok(q)? {
                w.found = true;
                if let Some(dcl) = q.distinct_clause().node() {
                    let cpy = planner::copy_object(dcl)?;
                    group_by_distinct(q, PgListRef::from_raw(cpy.cast()));
                }
            }
            for cte in q.cte_list().of::<pg_sys::CommonTableExpr>() {
                let saved = w.in_sublink;
                w.in_sublink = 0;
                let _ = sift_rs_plan_distinct_walker_node(
                    cte.ctequery().map_or(ptr::null_mut(), |q| q.as_ptr().cast()),
                    ctx,
                );
                w.in_sublink = saved;
            }
            for rte in q.rtable().of::<pg_sys::RangeTblEntry>() {
                if rte.rtekind() == pg_sys::RTEKind::RTE_SUBQUERY && !rte.security_barrier() {
                    let saved = w.in_sublink;
                    w.in_sublink = 0;
                    let _ = sift_rs_plan_distinct_walker_node(
                        rte.subquery().map_or(ptr::null_mut(), |sq| sq.as_ptr().cast()),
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
    let Some(query) = (unsafe { PgRef::<pg_sys::Query>::from_raw(q.cast()) }) else {
        return false;
    };
    if u64::from(query.command_type().0) != CMD_SELECT {
        return false;
    }
    let mut w = DistinctScopeWalk { found: false, in_sublink: 0 };
    let _ = unsafe { sift_rs_plan_distinct_walker_node(q, (&raw mut w).cast()) };
    w.found
}
