use crate::c::sift_host_free;
use crate::ile::keys_src::rel_scannable_impl;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::support::{group_by_distinct, pg_str_eq_ci, strip_relabel_node, text_const_datum};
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
use sift_pg_sys::pg as sys;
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
fn grain_unit_from_const(args: PgListRef<'_, sys::Node>, is_field: bool) -> Result<Option<(i32, i32)>, SiftError> {
    let Some(datum) = args.get(0).and_then(text_const_datum) else {
        return Ok(None);
    };
    unsafe {
        let mut name_p = ptr::null_mut();
        planner::call_host(|e| planner::sift_pg_plan_text_datum_get_cstring_7_0(&raw mut name_p, datum, e))?;
        let name = name_p.cast::<c_char>();
        let (mut keep, mut stays) = (0i32, 0i32);
        let len = if name.is_null() { 0 } else { CStr::from_ptr(name).to_bytes().len() };
        let ok = sift_rs_calendar_grain_unit(is_field, name, len, &mut keep, &mut stays);
        sift_host_free(name);
        Ok(ok.then_some((keep, stays)))
    }
}
fn grain_chain_of(n: PgRef<'_, sys::Node>, relid: u32) -> Result<Option<GrainChain>, SiftError> {
    let n = strip_relabel_node(n);
    if let Some(fe) = n.cast::<sys::FuncExpr>() {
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
    let Some(var) = n.cast::<sys::Var>() else {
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
    let Some(node) = (unsafe { PgRef::<sys::Node>::from_raw(n.cast()) }) else {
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
        if node.cast::<sys::Var>().is_some() {
            c.keep = 0;
            stop = true;
            return Ok(());
        }
        stop = crate::plan::bridge::support::walk_ast_sub(0, node, c)?;
        Ok(())
    });
    stop
}
pub unsafe extern "C" fn sift_agg_calendar_grains(e: *const c_void, relid: u32) -> c_int {
    let mut c = GrainWalkCtx { relid, keep: ALL_CELLS, any: false };
    let _ = unsafe { sift_rs_plan_grain_walker_node(e.cast_mut(), (&raw mut c).cast()) };
    if c.any { c.keep } else { 0 }
}
fn const_text_eq(node: PgRef<'_, sys::Node>, expected: &str) -> Result<bool, SiftError> {
    let Some(datum) = text_const_datum(node) else {
        return Ok(false);
    };
    let s = planner::text_datum_get_cstring(datum)?;
    let ok = !s.is_null() && pg_str_eq_ci(unsafe { CStr::from_ptr(s) }, expected);
    unsafe { sift_host_free(s) };
    Ok(ok)
}
/// The length in microseconds of the unit that the constant `node` names.
pub fn date_trunc_unit(node: Option<PgRef<'_, sys::Node>>) -> Result<Option<i64>, sift_host::SiftError> {
    let Some(datum) = node.and_then(text_const_datum) else {
        return Ok(None);
    };
    let name = planner::text_datum_get_cstring(datum)?;
    let mut stride = 0;
    // SAFETY: `name` is the string that the server just made, freed once here.
    let known = unsafe {
        let len = if name.is_null() { 0 } else { CStr::from_ptr(name).to_bytes().len() };
        let known = sift_rs_date_trunc_unit(name, len, &raw mut stride);
        sift_host_free(name);
        known
    };
    Ok(known.then_some(stride))
}
/// What `expr` truncates to a unit, and the length of the unit in microseconds.
pub fn date_trunc_source(
    expr: Option<PgRef<'_, sys::Node>>,
) -> Result<Option<(*const sift_abi::PgNode, i64)>, sift_host::SiftError> {
    let Some(fe) = expr.and_then(PgRef::cast::<sys::FuncExpr>) else {
        return Ok(None);
    };
    let args = fe.args();
    let Some(unit) = args.get(0) else { return Ok(None) };
    match (fe.funcid(), args.len()) {
        (F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT, 3)
            if let Some(tz) = args.get(2)
                && const_text_eq(tz, "Etc/UTC")? =>
        {
            ()
        }
        (F_DATE_TRUNC_TEXT_TIMESTAMP, 2) => (),
        _ => return Ok(None),
    }
    let Some(mut src) = args.get(1) else {
        return Ok(None);
    };
    if let Some(cfe) = src.cast::<sys::FuncExpr>() {
        let cargs = cfe.args();
        let inner = match cfe.funcid() {
            F_TIMESTAMP_DATE => cargs.get(0),
            F_TIMEZONE_TEXT_TIMESTAMPTZ
                if let Some(tz) = cargs.get(0)
                    && const_text_eq(tz, "Etc/UTC")? =>
            {
                cargs.get(1)
            }
            _ => Some(src),
        };
        let Some(inner) = inner else {
            return Ok(None);
        };
        src = inner;
    }
    Ok(date_trunc_unit(Some(unit))?.map(|stride| (src.as_ptr().cast_const().cast(), stride)))
}
pub unsafe extern "C" fn sift_agg_date_trunc_source(expr: *const c_void, stride_us: *mut i64) -> *const c_void {
    let mut source = ptr::null();
    crate::plan::bridge::support::pg_call(|| {
        if let Some((found, stride)) = date_trunc_source(unsafe { PgRef::from_raw(expr.cast()) })? {
            // SAFETY: C passes the address of its result.
            unsafe { *stride_us = stride };
            source = found;
        }
        Ok(())
    });
    source.cast()
}
/* ---- 4. Fact, Distinct & Semi-Scope Helpers ---- */
pub unsafe extern "C" fn sift_agg_compile_fact_source(p: *mut c_void, extra: *mut c_void, rel: *mut c_void) -> bool {
    let mut ok = false;
    crate::plan::bridge::support::pg_call(|| {
        // The host passes the live plan, source relation and optional grouping data.
        let (plan, extra, groups) = unsafe {
            let Some(plan) = p.cast::<crate::plan::abi::rewrite::CAggPlan>().as_mut() else { return Ok(()) };
            let groups = planner::pg_try(|| crate::plan::pb::exports::sift_agg_group_exprs_of(plan.root.cast()))?;
            if !plan.index.is_null() {
                planner::pg_try(|| {
                    crate::plan::cte::exports::sift_agg_plan_index(ptr::from_mut(plan).cast(), rel.cast())
                })?;
            } else if !planner::pg_try(|| {
                crate::plan::cte::exports::sift_agg_plan_table(ptr::from_mut(plan).cast(), plan.relid)
            })? {
                return Ok(());
            }
            (plan, PgRef::from_raw(extra.cast()), PgListRef::from_raw(groups.cast()))
        };
        ok = crate::plan::rewrites::plan::compile_on_impl(plan, extra, groups)?;
        if ok {
            return Ok(());
        }
        if u64::from(plan.why) != AGG_REFUSE_WHERE {
            return Ok(());
        }
        plan.batch_ok = true;
        ok = crate::plan::rewrites::plan::compile_on_impl(plan, extra, groups)?;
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
    root: PgRef<'_, sys::PlannerInfo>,
    input_rel: PgRef<'_, sys::RelOptInfo>,
    output_rel: PgRef<'_, sys::RelOptInfo>,
) -> Result<(), SiftError> {
    let Some(q) = root.parse() else {
        return Ok(());
    };
    if q.distinct_clause().is_empty()
        || q.has_distinct_on()
        || q.has_aggs()
        || !q.group_clause().is_empty()
        || !q.grouping_sets().is_empty()
        || q.having_qual().is_some()
        || root.upper_targets()[sys::UpperRelationKind::UPPERREL_DISTINCT.0 as usize].is_null()
    {
        return Ok(());
    }
    planner::pg_try(|| crate::plan::rewrites::path_build::sift_agg_stage_target(root, 5, output_rel))?;
    let mut keys: *mut sift_abi::PgNode = ptr::null_mut();
    let tlist = q.target_list().as_ptr();
    for item in q.distinct_clause().iter().flatten() {
        keys = planner::pg_try(|| unsafe {
            let expr = sift_pg_base::pg::server::get_sortgroupclause_expr(item.as_ptr().cast(), tlist.cast());
            sift_pg_base::pg::server::lappend(keys.cast(), expr.cast()).cast()
        })?;
    }
    let keys = unsafe { PgListRef::from_raw(keys.cast()) };
    let lookup = || {
        planner::pg_try(|| {
            crate::plan::join::plan::lookup::sift_agg_lookup_paths(root, input_rel, output_rel, None, keys)
        })
    };
    if input_rel.reloptkind() == sys::RelOptKind::RELOPT_JOINREL {
        lookup()?;
    } else {
        if !planner::pg_try(|| unsafe {
            crate::plan::pb::exports::sift_agg_plan_shape(
                root.as_ptr().cast(),
                input_rel.as_ptr().cast(),
                output_rel.as_ptr().cast(),
            )
        })? {
            return Ok(());
        }
        if !input_rel.part_scheme().is_null() && root.rte(input_rel.relid()).is_some_and(|r| r.inh()) {
            crate::plan::rewrites::partition::partition_paths_impl(
                Some(root),
                Some(input_rel),
                Some(output_rel),
                None,
                keys,
            )?;
        } else {
            lookup()?;
            crate::plan::rewrites::plan_paths::scan_paths_impl(root, input_rel, output_rel, None, keys)?;
        }
    }
    Ok(())
}
#[repr(C)]
struct DistinctScopeWalk {
    found: bool,
    in_sublink: c_int,
}
fn distinct_scope_ok(q: PgRef<'_, sys::Query>) -> Result<bool, SiftError> {
    let fromlist = q.jointree().map_or(PgListRef::NIL, PgRef::fromlist);
    let flen = fromlist.len();
    let joined = q.has_sub_links()
        || flen > 1
        || (flen == 1 && fromlist.get(0).is_some_and(|n| n.tag() == sys::NodeTag::T_JoinExpr));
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
    for rte in q.rtable().of::<sys::RangeTblEntry>() {
        if rte.rtekind() == sys::RTEKind::RTE_RELATION && rel_scannable_impl(rte.relid())? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub unsafe extern "C" fn sift_rs_plan_distinct_walker_node(n: *mut c_void, ctx: *mut c_void) -> bool {
    unsafe {
        let Some(node) = PgRef::<sys::Node>::from_raw(n.cast()) else {
            return false;
        };
        if node.list().and_then(|l| l.get(0)).is_some_and(|e| e.cast::<sys::Const>().is_some()) {
            return false;
        }
        let mut ret = false;
        crate::plan::bridge::support::pg_call(|| {
            let w = &mut *ctx.cast::<DistinctScopeWalk>();
            if let Some(sl) = node.cast::<sys::SubLink>() {
                let delta = i32::from(matches!(
                    sl.sub_link_type(),
                    sys::SubLinkType::ANY_SUBLINK | sys::SubLinkType::EXISTS_SUBLINK
                ));
                w.in_sublink += delta;
                let r = planner::expr_tree_walker_23_1(node, w);
                w.in_sublink -= delta;
                ret = r?;
                return Ok(());
            }
            let Some(q) = node.cast::<sys::Query>() else {
                ret = planner::expr_tree_walker_23_1(node, w)?;
                return Ok(());
            };
            if w.in_sublink == 0 && distinct_scope_ok(q)? {
                w.found = true;
                if let Some(dcl) = q.distinct_clause().node() {
                    let cpy = planner::copy_object(dcl)?;
                    group_by_distinct(q, PgListRef::from_raw(cpy.cast()));
                }
            }
            for cte in q.cte_list().of::<sys::CommonTableExpr>() {
                let saved = w.in_sublink;
                w.in_sublink = 0;
                let _ = sift_rs_plan_distinct_walker_node(
                    cte.ctequery().map_or(ptr::null_mut(), |q| q.as_ptr().cast()),
                    ctx,
                );
                w.in_sublink = saved;
            }
            for rte in q.rtable().of::<sys::RangeTblEntry>() {
                if rte.rtekind() == sys::RTEKind::RTE_SUBQUERY && !rte.security_barrier() {
                    let saved = w.in_sublink;
                    w.in_sublink = 0;
                    let _ = sift_rs_plan_distinct_walker_node(
                        rte.subquery().map_or(ptr::null_mut(), |sq| sq.as_ptr().cast()),
                        ctx,
                    );
                    w.in_sublink = saved;
                }
            }
            ret = crate::plan::bridge::support::walk_ast_sub(2, node, w)?;
            Ok(())
        });
        ret
    }
}
pub unsafe extern "C" fn sift_agg_distinct_semi_scope(q: *mut c_void) -> bool {
    let Some(query) = (unsafe { PgRef::<sys::Query>::from_raw(q.cast()) }) else {
        return false;
    };
    if u64::from(query.command_type().0) != CMD_SELECT {
        return false;
    }
    let mut w = DistinctScopeWalk { found: false, in_sublink: 0 };
    let _ = unsafe { sift_rs_plan_distinct_walker_node(q, (&raw mut w).cast()) };
    w.found
}
