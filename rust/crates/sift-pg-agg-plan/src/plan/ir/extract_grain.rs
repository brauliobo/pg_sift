use crate::c::sift_host_free;
use crate::ile::keys_src::rel_scannable_impl;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::support::{
    agg_plan_fields, agg_plan_seed_fields, allow_batches, const_fields, cte_fields, func_expr_fields,
    group_by_distinct, list_first, list_len, list_nth, node_kind, pg_str_eq_ci, planner_fields, query_fields,
    range_table_fields, relation_fields, rte_inherits, starts_with_const, strip_relabel_node, sublink_is_any_or_exists,
    var_fields,
};
use crate::plan::ir::extract::*;
use crate::plan::join::pg::u64_p;
use crate::plan::pb::exports::join::sift_agg_utc_zone;
use crate::plan::qual::normalize::{
    SiftRsCalendarGrainStepArgs, sift_rs_calendar_grain_step, sift_rs_calendar_grain_unit, sift_rs_date_trunc_unit,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::{DATEOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_base::pg::ast::list_iter_ptr;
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
    let Some(first) = args.iter().flatten().next() else {
        return Ok(None);
    };
    let Some(datum) = crate::plan::bridge::support::text_const_datum(first.as_ptr().cast()) else {
        return Ok(None);
    };
    unsafe {
        let mut name_p = ptr::null_mut();
        planner::call_host(|e| planner::sift_pg_plan_text_datum_get_cstring_7_0(&raw mut name_p, datum, e))?;
        let name = name_p.cast::<c_char>();
        let len = if name.is_null() { 0 } else { CStr::from_ptr(name).to_bytes().len() };
        let (mut keep, mut stays) = (0i32, 0i32);
        let ok = sift_rs_calendar_grain_unit(is_field, name, len, &mut keep, &mut stays);
        sift_host_free(name);
        Ok(ok.then_some((keep, stays)))
    }
}
fn grain_chain_of(n: Option<PgRef<'_, sys::Node>>, relid: u32) -> Result<Option<GrainChain>, SiftError> {
    let Some(n) = n else { return Ok(None) };
    let n = strip_relabel_node(n.as_ptr().cast());
    if n.is_null() {
        return Ok(None);
    }
    let k = node_kind(n);
    if k == 3 {
        let mut fi = [0u64; 5];
        let _ = func_expr_fields(n, fi.as_mut_ptr().cast());
        let fid = fi[0] as u32;
        let args = crate::pg::u64_const::<sift_abi::PgList>(fi[4]);
        let nargs = list_len(args.cast());
        if nargs == 0 {
            return Ok(None);
        }
        let mut arg = list_nth(args.cast(), nargs - 1);
        let in_clock;
        let mut own = GrainChain { clock: PG_CK_PLAIN, keep: 0, stays: ALL_CELLS };
        match fid {
            F_DATE_TRUNC_TEXT_TIMESTAMP | F_DATE_TRUNC_TEXT_TIMESTAMPTZ => {
                in_clock = if fid == F_DATE_TRUNC_TEXT_TIMESTAMP { PG_CK_PLAIN } else { PG_CK_LOCAL };
                own.clock = in_clock;
                let Some((kp, st)) = grain_unit_from_const(unsafe { PgListRef::from_raw(args.cast()) }, false)? else {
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
                let Some((kp, st)) = grain_unit_from_const(unsafe { PgListRef::from_raw(args.cast()) }, false)? else {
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
                let Some((kp, st)) = grain_unit_from_const(unsafe { PgListRef::from_raw(args.cast()) }, true)? else {
                    return Ok(None);
                };
                own.keep = kp;
                own.stays = st;
            }
            F_TIMEZONE_TEXT_TIMESTAMPTZ => {
                in_clock = PG_CK_UTC;
                own.clock = PG_CK_PLAIN;
                if nargs != 2 || !unsafe { sift_agg_utc_zone(list_first(args.cast()).cast()) } {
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
        let Some(inner) = grain_chain_of(unsafe { PgRef::from_raw(arg.cast()) }, relid)? else {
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
    if k != 1 {
        return Ok(None);
    }
    let mut vi = [0u64; 6];
    let _ = var_fields(n, vi.as_mut_ptr().cast());
    let vartype = vi[3] as u32;
    if (vi[0] as u32) != relid || (vi[2] as u32) != 0 || !matches!(vartype, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID) {
        return Ok(None);
    }
    Ok(Some(GrainChain {
        clock: if vartype == TIMESTAMPTZOID { PG_CK_UTC } else { PG_CK_PLAIN },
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
        if let Some(ch) = grain_chain_of(unsafe { PgRef::from_raw(n.cast()) }, c.relid)? {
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
    let mut c = GrainWalkCtx { relid, keep: ALL_CELLS, any: false };
    let _ = unsafe { sift_rs_plan_grain_walker_node(e.cast_mut(), (&raw mut c).cast()) };
    if c.any { c.keep } else { 0 }
}
fn const_text_eq(node: Option<PgRef<'_, sys::Node>>, expected: &str) -> Result<bool, SiftError> {
    let Some(node) = node else { return Ok(false) };
    let node = node.as_ptr().cast();
    if node_kind(node) != 2 {
        return Ok(false);
    }
    let mut c = [0u64; 4];
    let _ = const_fields(node, c.as_mut_ptr().cast());
    if c[0] != 0 || (c[1] as u32) != TEXTOID {
        return Ok(false);
    }
    let s = planner::text_datum_get_cstring(c[2])?;
    let ok = pg_str_eq_ci(s, expected);
    unsafe { sift_host_free(s) };
    Ok(ok)
}
/// The length in microseconds of the unit that the constant `node` names.
pub fn date_trunc_unit(node: *const sift_abi::PgNode) -> Result<Option<i64>, sift_host::SiftError> {
    if node_kind(node) != 2 {
        return Ok(None);
    }
    let mut c = [0u64; 4];
    let _ = const_fields(node, c.as_mut_ptr().cast());
    if c[0] != 0 || (c[1] as u32) != TEXTOID {
        return Ok(None);
    }
    let name = planner::text_datum_get_cstring(c[2])?;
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
    expr: *const sift_abi::PgNode,
) -> Result<Option<(*const sift_abi::PgNode, i64)>, sift_host::SiftError> {
    if node_kind(expr) != 3 {
        return Ok(None);
    }
    let mut fi = [0u64; 5];
    let _ = func_expr_fields(expr, fi.as_mut_ptr().cast());
    let fid = fi[0] as u32;
    let args = crate::pg::u64_const::<PgList>(fi[4]);
    let nargs = list_len(args.cast());
    let mut src = if fid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ_TEXT
        && nargs == 3
        && const_text_eq(unsafe { PgRef::from_raw(list_nth(args.cast(), 2).cast()) }, "Etc/UTC")?
    {
        list_nth(args.cast(), 1)
    } else if fid == F_DATE_TRUNC_TEXT_TIMESTAMP && nargs == 2 {
        list_nth(args.cast(), 1)
    } else {
        return Ok(None);
    };
    if node_kind(src) == 3 {
        let mut cfi = [0u64; 5];
        let _ = func_expr_fields(src, cfi.as_mut_ptr().cast());
        let cfid = cfi[0] as u32;
        let cargs = crate::pg::u64_const::<PgList>(cfi[4]);
        if cfid == F_TIMESTAMP_DATE {
            src = list_first(cargs.cast());
        } else if cfid == F_TIMEZONE_TEXT_TIMESTAMPTZ
            && const_text_eq(unsafe { PgRef::from_raw(list_first(cargs.cast()).cast()) }, "Etc/UTC")?
        {
            src = list_nth(cargs.cast(), 1);
        }
    }
    let stride = date_trunc_unit(list_first(args.cast()))?;
    Ok(stride.map(|stride| (src.cast_const(), stride)))
}
pub unsafe extern "C" fn sift_agg_date_trunc_source(expr: *const c_void, stride_us: *mut i64) -> *const c_void {
    let mut source = ptr::null();
    crate::plan::bridge::support::pg_call(|| {
        if let Some((found, stride)) = date_trunc_source(expr.cast())? {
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
            crate::plan::rewrites::plan::sift_agg_compile_on(
                p.cast::<crate::plan::abi::rewrite::CAggPlan>().as_mut(),
                PgRef::from_raw(extra.cast()),
                PgListRef::from_raw(groups.cast()),
            )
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
            crate::plan::rewrites::plan::sift_agg_compile_on(
                p.cast::<crate::plan::abi::rewrite::CAggPlan>().as_mut(),
                PgRef::from_raw(extra.cast()),
                PgListRef::from_raw(groups.cast()),
            )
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
    root: PgRef<'_, sys::PlannerInfo>,
    input_rel: PgRef<'_, sys::RelOptInfo>,
    output_rel: PgRef<'_, sys::RelOptInfo>,
) -> Result<(), SiftError> {
    let mut ri = [ptr::null_mut::<sift_abi::PgNode>(); 5];
    let _ = planner_fields(root.as_ptr().cast(), ri.as_mut_ptr().cast());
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
    planner::pg_try(|| crate::plan::rewrites::path_build::sift_agg_stage_target(root, 5, output_rel))?;
    let mut keys: *mut sift_abi::PgNode = ptr::null_mut();
    let dcl = qi[6].cast_const();
    let tlist = qi[3].cast::<c_void>();
    for i_item in unsafe { list_iter_ptr::<sift_abi::PgNode>(dcl.cast()) } {
        keys = planner::pg_try(|| unsafe {
            let expr = sift_pg_base::pg::server::get_sortgroupclause_expr(i_item.cast(), tlist.cast());
            sift_pg_base::pg::server::lappend(keys.cast(), expr.cast()).cast()
        })?;
    }
    let mut ir = [ptr::null_mut::<sift_abi::PgNode>(); 12];
    let _ = relation_fields(input_rel.as_ptr().cast(), ir.as_mut_ptr().cast());
    let keys = unsafe { PgListRef::from_raw(keys.cast()) };
    let lookup = || {
        planner::pg_try(|| {
            crate::plan::join::plan::lookup::sift_agg_lookup_paths(root, input_rel, output_rel, None, keys)
        })
    };
    if u64_p(ir[9]) == RELOPT_JOINREL {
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
        if !ir[5].is_null() && rte_inherits(root.as_ptr().cast(), ir[10].cast_const().cast()) != 0 {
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
    let q = q.as_ptr().cast();
    let mut qi = [ptr::null_mut::<PgList>(); 8];
    let _ = query_fields(q, qi.as_mut_ptr().cast());
    let fl = u64_p(qi[1]);
    let fromlist = qi[7].cast_const();
    let flen = list_len(fromlist.cast());
    let joined = (fl & 8) != 0 || flen > 1 || (flen == 1 && node_kind(list_first(fromlist.cast())) == 13);
    let bad = 2048 | 1024 | 8192 | 32 | 128 | 16 | 4096 | 256 | 1;
    if u64_p(qi[0]) != CMD_SELECT || (fl & 64) == 0 || (fl & bad) != 0 || !joined {
        return Ok(false);
    }
    if planner::pg_try(|| unsafe { sift_pg_base::pg::server::contain_volatile_functions(qi[3].cast()) })? {
        return Ok(false);
    }
    let rtable = qi[2].cast_const();
    for i_item in unsafe { list_iter_ptr::<sift_abi::PgNode>(rtable.cast()) } {
        let mut ri = [0u64; 7];
        let _ = range_table_fields(i_item, ri.as_mut_ptr().cast());
        if ri[0] == RTE_RELATION && rel_scannable_impl(ri[1] as u32)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub unsafe extern "C" fn sift_rs_plan_distinct_walker_node(n: *mut c_void, ctx: *mut c_void) -> bool {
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
                let r = planner::expr_tree_walker_23_1(n.cast(), ctx.cast());
                w.in_sublink -= delta;
                ret = r?;
                return Ok(());
            }
            if k != 11 {
                ret = planner::expr_tree_walker_23_1(n.cast(), ctx.cast())?;
                return Ok(());
            }
            if w.in_sublink == 0
                && let Some(query) = PgRef::from_raw(n.cast())
                && distinct_scope_ok(query)?
            {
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
                    let _ = sift_rs_plan_distinct_walker_node(crate::pg::node_ptr(ri[6]).cast(), ctx);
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
    let mut w = DistinctScopeWalk { found: false, in_sublink: 0 };
    let _ = unsafe { sift_rs_plan_distinct_walker_node(q, (&raw mut w).cast()) };
    w.found
}
