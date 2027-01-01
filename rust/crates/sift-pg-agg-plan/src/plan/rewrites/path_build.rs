//! Rust implementation of `path_build` (`sift_agg_make_simple_agg`,
//! `sift_agg_explain_*`, `sift_agg_make_path`, `sift_agg_make_parallel_path`,
//! `sift_agg_stage_target`, `sift_agg_collect_params`, `sift_agg_plan_scan`,
//! `sift_agg_scan_tlist`, `sift_agg_postgres_*_path`,
//! `sift_agg_price_distinct_sorts`), replacing
//! `src/host_pg/agg_plan_pl_path_build.c`.

#![cfg(feature = "host-pg")]

use crate::plan::cte::leaf;
use crate::plan::host::fields;
use crate::plan::host::pg::RelationPaths;
use crate::plan::host::rewrite::{catalog, set};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRelOptInfo, PgList, PgNode};
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as sys;

use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;

use sift_pg_agg_abi::agg::CSiftAggSpec;

use crate::hooks::explain_index;
use crate::plan::abi::rewrite::{
    AGG_HASHED, AGG_PLAIN, AGG_SORTED, CAggPlan, FIRST_LOW_INVALID_HEAP_ATTNO, PVC_INCLUDE_AGGREGATES,
    PVC_INCLUDE_PLACEHOLDERS, PVC_INCLUDE_WINDOWFUNCS, REWRITE_TAG_AGG_PATH as TAG_AGG_PATH,
    REWRITE_TAG_AGGREF as TAG_AGGREF, REWRITE_TAG_PARAM as TAG_PARAM, REWRITE_TAG_PROJ_PATH as TAG_PROJ_PATH,
    REWRITE_TAG_SUBPLAN as TAG_SUBPLAN, REWRITE_TAG_VAR as TAG_VAR, TAG_GROUP_PATH, TAG_GSETS_PATH,
};
use crate::plan::bridge::pg::{
    bms_add_member, bms_is_empty, bms_is_member, copy_object, lappend, list_nth, pg_equal, run_pg, tag_of, tlist_add,
};
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::cte::exports::sift_cte_join_needs_deferred_fence;
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::join::search::exports::join_has_custom_path;
use crate::plan::pb::cost_scan::distinct_sort_cost_rs;

pub fn make_path_impl<'a>(
    output_rel: Option<PgRef<'a, sys::RelOptInfo>>,
    methods: Option<PgRef<'a, sys::CustomPathMethods>>,
    startup: f64,
    total: f64,
    rows: f64,
    pathkeys: PgListRef<'a, sys::Node>,
    custom_private: PgListRef<'a, sys::Node>,
    custom_paths: PgListRef<'a, sys::Path>,
) -> Result<crate::plan::host::pg::PathCandidate<'a>, SiftError> {
    let node = crate::plan::host::pg::make_or_copy(21, ptr::null_mut())?;
    // SAFETY: make_or_copy allocates a CustomPath in the current planner context.
    let cp = unsafe { sift_pg_base::pg::planner::live::<sys::CustomPath, _>(node)? };
    let clamped = crate::plan::host::pg::clamp_rows(rows)?;
    set::custom_path(cp, methods, custom_paths, custom_private);
    set::path_parent(cp.path(), output_rel, output_rel.and_then(|r| r.reltarget()));
    set::path_keys(cp.path(), pathkeys.as_ptr().cast(), clamped.to_bits());
    sift_pg_base::pg::planner::set_costs(cp.path(), startup, total);
    // SAFETY: the new custom path has not been shared.
    unsafe { crate::plan::host::pg::PathCandidate::new(node) }
}

fn path_build_ext(_op: u32, a: u64, b: u64, c: u64, d: i32, in_u64: &[u64], _i: &[i32]) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let a_p = crate::pg::node_ptr(a);
    let b_p = crate::pg::node_ptr(b);
    let c_p = crate::pg::node_ptr(c);
    match d {
        1 => {
            if b == 1 {
                let p0 = nodes::path(unsafe { PgRef::from_raw(a_p.cast()) });
                let pi_null = ((p0[0] >> 18) & 1) != 0;
                let not_pa = ((p0[0] >> 16) & 1) == 0;
                let psafe = ((p0[0] >> 17) & 1) != 0;
                out[0] = u64::from(pi_null) | (u64::from(not_pa) << 1) | (u64::from(psafe) << 2);
                out[1] = p0[3];
            } else {
                let p2 = nodes::path_children(unsafe { PgRef::from_raw(a_p.cast()) });
                let t = tag_of(crate::pg::planner_node(&a_p));
                if matches!(t, 62 | 63 | 64) {
                    out[0] = p2[0];
                    out[1] = p2[1];
                } else {
                    out[0] = p2[0];
                }
            }
        }
        2 => out[0] = crate::plan::host::pg::compare_total(a_p, b_p)? as u64,
        3 => {
            out[0] =
                (crate::plan::host::pg::sort_path(a_p, b_p, c_p, crate::pg::node_ptr(in_u64[0]), -1.0)?) as usize as u64
        }
        4 => {
            let g2 = nodes::path_children(unsafe { PgRef::from_raw(c_p.cast()) });
            let fresh = catalog::grouping_path(
                a_p,
                b_p,
                crate::pg::node_ptr(in_u64[0]),
                crate::pg::node_ptr(copy_object(unsafe {
                    sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(in_u64[1]))
                })?),
                g2[1],
                crate::pg::node_ptr(g2[2]),
            )?;
            let pp = in_u64[2];
            let target = crate::pg::node_ptr(in_u64[3]);
            let out_tgt = read::relopt_reltarget(crate::pg::planner_node(&b_p)).cast();
            let project = if pp != 0 {
                // SAFETY: the grouping path and its input share the output relation's planner lifetime.
                let (new, parent, source) = unsafe {
                    (
                        sift_pg_base::pg::planner::live(fresh)?,
                        PgRef::from_raw(b_p.cast()),
                        sift_pg_base::pg::planner::live::<sys::Path, _>(c_p)?,
                    )
                };
                set::path_parent(new, parent, source.pathtarget());
                true
            } else {
                target != out_tgt
                    && !pg_equal(
                        crate::pg::planner_node(&(read::target_exprs(crate::pg::planner_node(&target))).cast()),
                        crate::pg::planner_node(&(read::target_exprs(crate::pg::planner_node(&out_tgt))).cast()),
                    )?
            };
            out[0] = crate::pg::p2u(if project {
                crate::plan::host::pg::project_path(a_p, crate::pg::node_ptr(b), fresh, target)?
            } else {
                fresh
            });
        }
        6 => out[0] = crate::plan::host::pg::pathkeys_contained(crate::pg::node_ptr(a), b_p)?,
        7 => {
            let a2 = nodes::path_children(unsafe { PgRef::from_raw(b_p.cast()) });
            let groups = f64::from_bits(a2[1]).max(1.0);
            let sub_rows = f64::from_bits(read::path_rows(crate::pg::planner_node(&crate::pg::node_ptr(a2[0]))));
            let cost = distinct_sort_cost_rs(unsafe { PgRef::from_raw(a_p.cast()) }, sub_rows / groups)?;
            let p1 = nodes::path_cost(unsafe { PgRef::from_raw(b_p.cast()) });
            let ns = f64::from_bits(p1[1]) + cost;
            let nt = f64::from_bits(p1[2]) + groups * cost;
            set::path_cost(crate::pg::required_node(&b_p)?, ns.to_bits(), nt.to_bits());
            out[0] = u64::from(cost > 0.0);
        }
        _ => {}
    }
    Ok(out)
}

pub fn collect_params_impl<'a>(
    n: Option<PgRef<'a, sys::Node>>,
    out: &mut dyn FnMut(PgRef<'a, sys::Node>) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let Some(node) = n else { return Ok(()) };
    let n = node.as_ptr().cast();
    match tag_of(crate::pg::planner_node(&n)) {
        TAG_SUBPLAN => return Ok(()),
        TAG_PARAM => return out(node),
        _ => {}
    }
    for k in super::children(node, false, None)? {
        collect_params_impl(k, out)?;
    }
    Ok(())
}

pub fn spec_collect_params_impl<'a>(
    sp: &'a CSiftAggSpec,
    out: &mut impl FnMut(PgRef<'a, sys::Node>) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    // The spec owns the expression trees and both lists of lists for this traversal.
    let (exprs, pgexpr, ext) = unsafe {
        (
            [sp.indexqual, sp.vqual, sp.filter, sp.topk_count, sp.prune_array, sp.skip]
                .map(|p| PgRef::from_raw(p.cast())),
            PgListRef::<sys::Node>::from_raw(sp.pgexpr.cast()),
            sp.ext.as_ref(),
        )
    };
    for node in exprs {
        collect_params_impl(node, out)?;
    }
    let mut r = sp.route;
    while !r.is_null() {
        let ri = nodes::scope_route(r.cast());
        collect_params_impl(unsafe { PgRef::from_raw(crate::pg::node_ptr(ri[1]).cast()) }, out)?;
        r = crate::pg::node_ptr(ri[0]).cast();
    }
    for item in pgexpr.iter().flatten() {
        collect_params_impl(item.list().and_then(|l| l.get(0)), out)?;
    }
    let Some(x) = ext else { return Ok(()) };
    let (exprs, tests) = unsafe {
        (
            [x.r#where, x.heap_where, x.jexpr].map(|p| PgRef::from_raw(p.cast())),
            PgListRef::<sys::Node>::from_raw(x.test_quals.cast()),
        )
    };
    for node in exprs {
        collect_params_impl(node, out)?;
    }
    for list in tests.iter().flatten().filter_map(PgRef::list) {
        for q in list.iter().take(4) {
            collect_params_impl(q, out)?;
        }
    }
    Ok(())
}

fn renumber_aggs_walk(n: Option<PgRef<'_, sys::Node>>, seen: &mut Vec<PgRef<'_, sys::Node>>) -> Result<(), SiftError> {
    let Some(node) = n else { return Ok(()) };
    let n = node.as_ptr().cast::<PgNode>();
    if tag_of(crate::pg::planner_node(&n)) == TAG_AGGREF {
        if (nodes::aggregate_options(crate::pg::planner_node(&n))[3] as u16) == 0 {
            let key = crate::pg::node_ptr(copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(n) })?);
            set::agg_numbers(crate::pg::required_node(&key)?, (-1i64) as u64, (-1i64) as u64);
            let mut idx = -1i32;
            for (i, &s) in seen.iter().enumerate() {
                if pg_equal(crate::pg::planner_node(&key), crate::pg::planner_node(&s.as_ptr().cast()))? {
                    idx = i as i32;
                    break;
                }
            }
            if idx < 0 {
                idx = seen.len() as i32;
                seen.push(
                    unsafe { PgRef::from_raw(key.cast()) }
                        .ok_or_else(|| SiftError::invalid("missing aggregate copy"))?,
                );
            }
            set::agg_numbers(crate::pg::required_node(&n)?, i64::from(idx) as u64, i64::from(idx) as u64);
        }
        return Ok(());
    }
    for k in super::children(node, false, None)? {
        renumber_aggs_walk(k, seen)?;
    }
    Ok(())
}

pub fn postgres_path_for<'pg>(
    root: Option<PgRef<'pg, sys::PlannerInfo>>,
    input_rel: Option<PgRef<'pg, sys::RelOptInfo>>,
    out_rel: Option<PgRef<'pg, sys::RelOptInfo>>,
    target: Option<PgRef<'pg, sys::PathTarget>>,
    having: Option<PgRef<'pg, sys::Node>>,
    groups: f64,
    serial_only: bool,
) -> Result<crate::pg::NodeOpt<'pg>, SiftError> {
    let p0 = nodes::planner(root);
    let p4 = nodes::planner_global(root);
    let q1 = nodes::grouping(root.and_then(|r| r.parse()));
    let cheapest = input_rel.and_then(|rel| rel.cheapest_total_path()).as_ptr().cast::<sift_abi::PgNode>();
    let lists = input_rel.map(RelationPaths::new);
    let paths = lists.as_ref().map_or(0, |rel| crate::pg::p2u(rel.paths().as_ptr()));
    let root = root.as_ptr().cast::<sift_abi::PgNode>();
    let input_rel = input_rel.as_ptr().cast::<sift_abi::PgNode>();
    let out_rel = out_rel.as_ptr().cast::<sift_abi::PgNode>();
    let target = target.as_ptr().cast::<sift_abi::PgNode>();
    let having = having.as_ptr().cast::<sift_abi::PgNode>();

    let hashed = p0[2] != 0 && (p4[0] >> 32) as i32 == 0 && catalog::group_hashable(crate::pg::node_ptr(p0[2]))? != 0;
    let strategy = if hashed {
        AGG_HASHED
    } else if q1[0] != 0 {
        AGG_SORTED
    } else {
        AGG_PLAIN
    };
    if q1[1] != 0 {
        let host = PtRestHost::new(&path_build_ext);
        let mut res = [0u64; 2];
        let args = [
            (root) as usize as u64,
            (input_rel) as usize as u64,
            cheapest as usize as u64,
            paths,
            (out_rel) as usize as u64,
            crate::plan::host::client::fd_get(out_rel, fields::FD_RELOPTINFO_PATHLIST),
            (target) as usize as u64,
            (having) as usize as u64,
            u64::from(serial_only),
        ];
        run_plan_tail_entry(33, &host, &args, &mut res)?;
        return Ok(unsafe { crate::pg::borrow_node(crate::pg::node_ptr(res[0])) });
    }
    let mut in_p = if serial_only {
        let host = PtRestHost::new(&path_build_ext);
        let mut res = [0u64; 2];
        run_plan_tail_entry(32, &host, &[cheapest as usize as u64, paths], &mut res)?;
        crate::pg::node_ptr(res[0])
    } else {
        cheapest
    };
    if in_p.is_null() {
        return Ok(None);
    }
    let agg_target = catalog::copy_target(target)?;
    let agg_having = crate::pg::node_ptr(copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(having) })?);
    let tex = copy_object(unsafe {
        sift_pg_base::pg::borrow::PgRef::from_raw((read::target_exprs(crate::pg::planner_node(&target))).cast())
    })?;
    set::target_exprs(crate::pg::required_node(&agg_target)?, tex);
    let mut seen = Vec::new();
    let roots = unsafe { [PgRef::from_raw(crate::pg::node_ptr(tex).cast()), PgRef::from_raw(agg_having.cast())] };
    for root in roots {
        renumber_aggs_walk(root, &mut seen)?;
    }
    let gpks = read::planner_group_keys(crate::pg::planner_node(&root)).cast::<c_void>();
    if !hashed
        && crate::plan::host::pg::pathkeys_contained(
            gpks.cast(),
            read::path_keys(crate::pg::planner_node(&in_p)).cast(),
        )? == 0
    {
        in_p = crate::plan::host::pg::sort_path(root, input_rel, in_p, gpks.cast(), -1.0)?;
    }
    let _ = crate::plan::host::pg::cost_target(root, agg_target)?;
    Ok(unsafe {
        crate::pg::borrow_node({
            catalog::aggregate_path(
                PgRef::from_raw(root),
                PgRef::from_raw(out_rel),
                PgRef::from_raw(in_p),
                PgRef::from_raw(agg_target),
                u64::from(strategy),
                PgRef::from_raw(crate::pg::node_ptr(p0[2])),
                PgRef::from_raw(agg_having),
                groups.to_bits(),
            )
        }?)
    })
}

pub fn postgres_join_path_impl<'pg>(ap: &'pg CAggPlan) -> Result<crate::pg::NodeOpt<'pg>, SiftError> {
    let inputs = ap.inputs();
    let (Some(planner), Some(output)) = (inputs.planner, inputs.output) else { return Ok(None) };
    let root = planner.as_ptr().cast::<c_void>();
    if planner.tuple_fraction() != 0.0
        || planner.parse().is_some_and(|q| q.limit_count().is_some() || q.limit_offset().is_some())
        || unsafe { sift_pg_base::pg::pg_try_call(|| sift_cte_join_needs_deferred_fence(root.cast())) }? as u64 != 0
    {
        return Ok(None);
    }
    let source = RelationPaths::new(output);
    let Some(path) = source.cheapest_matching(|path| Ok(!join_has_custom_path(path)?))? else {
        return Ok(None);
    };
    let best = path.as_ptr().cast::<PgNode>();
    let bpks = path.pathkeys().as_ptr();
    if crate::plan::host::pg::pathkeys_contained(planner.sort_pathkeys().as_ptr().cast(), bpks.cast())? == 0
        || crate::plan::host::pg::pathkeys_contained(planner.distinct_pathkeys().as_ptr().cast(), bpks.cast())? == 0
        || crate::plan::host::pg::pathkeys_contained(planner.window_pathkeys().as_ptr().cast(), bpks.cast())? == 0
    {
        return Ok(None);
    }
    let k = match tag_of(crate::pg::planner_node(&best.cast())) {
        TAG_AGG_PATH => 27,
        TAG_GROUP_PATH => 28,
        TAG_GSETS_PATH => 29,
        TAG_PROJ_PATH => 30,
        _ => return Ok(None),
    };
    Ok(unsafe { crate::pg::borrow_node(crate::plan::host::pg::make_or_copy(k, best.cast())?) })
}

pub fn price_distinct_sorts_impl(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    out_rel: Option<PgRef<'_, sys::RelOptInfo>>,
) -> Result<(), SiftError> {
    let ordered = root.map_or(0, |r| r.num_ordered_aggs());
    let root = root.as_ptr().cast::<sift_abi::PgNode>();
    let lists = out_rel.map(RelationPaths::new);

    if ordered == 0 {
        return Ok(());
    }
    let pl = lists.as_ref().map_or(PgListRef::NIL, RelationPaths::paths).as_ptr();
    let host = PtRestHost::new(&path_build_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(34, &host, &[(root) as usize as u64, (pl) as usize as u64], &mut out)?;
    if out[0] != 0 {
        let _ = crate::plan::host::pg::sort_paths(pl.cast())?;
    }
    Ok(())
}

// ---- Exported C-ABI entrypoints ----

pub unsafe extern "C" fn sift_agg_explain_index(es: *mut sift_abi::PgExplainState, relid: u32, is_table: bool) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            let lbl = if is_table { b"Table\0".as_slice() } else { b"Index\0".as_slice() };
            let rnm = crate::pg::node_ptr(catalog::relation_name(u64::from(relid))?.0);
            let _ = catalog::explain_text(
                PgRef::from_raw(lbl.as_ptr() as *mut PgNode),
                PgRef::from_raw(rnm),
                PgRef::from_raw(es.cast()),
            )?;
            if !is_table {
                explain_index(es.cast(), relid)?;
            }
            Ok(())
        });
    }
}

pub unsafe extern "C" fn sift_agg_explain_count(es: *mut sift_abi::PgExplainState, label: *const c_char, value: i64) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            let _ = catalog::explain_integer(
                PgRef::from_raw(label as *mut PgNode),
                value as u64,
                PgRef::from_raw(es.cast()),
            )?;
            Ok(())
        });
    }
}

pub unsafe extern "C" fn sift_agg_add_path(
    output_rel: *mut HostRelOptInfo,
    methods: *const c_void,
    startup: f64,
    total: f64,
    rows: f64,
    pathkeys: *mut PgList,
    custom_private: *mut PgList,
    custom_paths: *mut PgList,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            make_path_impl(
                PgRef::from_raw(output_rel.cast()),
                PgRef::from_raw(methods.cast()),
                startup,
                total,
                rows,
                PgListRef::from_raw(pathkeys.cast()),
                PgListRef::from_raw(custom_private.cast()),
                PgListRef::from_raw(custom_paths.cast()),
            )?
            .publish(&mut RelationPaths::new(crate::pg::required_node(&output_rel.cast())?))
        });
    }
}

pub unsafe extern "C" fn sift_agg_make_path(
    output_rel: *mut HostRelOptInfo,
    methods: *const c_void,
    startup: f64,
    total: f64,
    rows: f64,
    pathkeys: *mut PgList,
    custom_private: *mut PgList,
    custom_paths: *mut PgList,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(ptr::null_mut(), || {
            (make_path_impl(
                PgRef::from_raw(output_rel.cast()),
                PgRef::from_raw(methods.cast()),
                startup,
                total,
                rows,
                PgListRef::from_raw(pathkeys.cast()),
                PgListRef::from_raw(custom_private.cast()),
                PgListRef::from_raw(custom_paths.cast()),
            ))
            .map(|p| p.into_raw().cast())
        })
    }
}

pub unsafe extern "C" fn sift_agg_make_parallel_path(
    output_rel: *mut HostRelOptInfo,
    methods: *const c_void,
    startup: f64,
    total: f64,
    rows: f64,
    nworkers: i32,
    pathkeys: *mut PgList,
    custom_private: *mut PgList,
    custom_paths: *mut PgList,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        let p = sift_agg_make_path(output_rel, methods, startup, total, rows, pathkeys, custom_private, custom_paths);
        if let Some(path) = PgRef::from_raw(p.cast()) {
            set::parallelism(path, true, true, nworkers);
        }
        p
    }
}

pub fn sift_agg_stage_target(root: PgRef<'_, sys::PlannerInfo>, stage: u32, output_rel: PgRef<'_, sys::RelOptInfo>) {
    let t = nodes::upper_target(root.as_ptr().cast(), u64::from(stage));
    set::rel_target(output_rel, t);
}
pub unsafe extern "C" fn sift_agg_plan_scan(
    root: *mut sift_abi::HostPlannerInfo,
    best: *mut c_void,
    tlist: *mut PgList,
    methods: *const c_void,
    indexoid: u32,
    exprs: *const PgList,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(ptr::null_mut(), || {
            sift_pg_base::pg::planning::planning(root.cast(), |plan| {
                let path = plan.given(best.cast());
                let b0 = nodes::path(path);
                let b2 = nodes::path_children(path);
                let mut scan = set::ScanPlan::new(plan, b2[3], (b0[0] >> 17) & 1 != 0)?;
                scan.output(PgListRef::from_raw(tlist.cast()), PgListRef::NIL);
                let private = crate::pg::node_ptr(b2[2]);
                let targets = list_nth(crate::pg::planner_list(&private), 1).as_ptr().cast::<sift_abi::PgList>();
                let mut ce = ptr::null_mut::<PgNode>();
                collect_params_impl(plan.given(exprs.cast()), &mut |v| {
                    ce = (lappend(sift_pg_base::pg::borrow::PgListRef::from_raw((ce).cast()), v.as_ptr() as u64)?)
                        .as_ptr();
                    Ok(())
                })?;
                scan.data(
                    PgListRef::from_raw(targets.cast()),
                    PgListRef::from_raw(private.cast()),
                    PgListRef::from_raw(ce.cast()),
                )?;
                set::add_relation(plan.root(), indexoid)?;
                Ok(scan.finish(PgListRef::NIL, plan.required(methods.cast())?).as_ptr().cast())
            })
        })
    }
}

pub unsafe extern "C" fn sift_agg_scan_tlist(exprs: *const PgList, relid: u32, extra: c_int) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(ptr::null_mut(), || {
            let fl = PVC_INCLUDE_AGGREGATES | PVC_INCLUDE_WINDOWFUNCS | PVC_INCLUDE_PLACEHOLDERS;
            let vs = crate::plan::host::pg::ast_var_clause(exprs as *mut PgNode, fl as i64)?;
            let (mut tlist, mut seen_vars) = (ptr::null_mut::<PgList>(), ptr::null_mut::<PgNode>());
            for &n in leaf::p_list_slice(vs) {
                let t = tag_of(crate::pg::planner_node(&n));
                let is_var = t == TAG_VAR && {
                    let v0 = nodes::var(sift_pg_base::pg::borrow::PgRef::from_raw(n.cast()));
                    (v0[0] as u32) == relid && (v0[2] as u32) == 0
                };
                let plain_var =
                    is_var && bms_is_empty(crate::plan::host::client::fd_get(n, fields::FD_VAR_VARNULLINGRELS));
                let bit = if plain_var { (read::var_attno(n) as i64 as i32) - FIRST_LOW_INVALID_HEAP_ATTNO } else { 0 };
                if !is_var && (extra == 0 || sift_pg_sys::pg_node_tag(n.cast()) != extra) {
                    return Ok(ptr::null_mut());
                }
                if plain_var {
                    if bms_is_member(bit, sift_pg_base::pg::borrow::PgSet::from_raw(seen_vars.cast()))? {
                        continue;
                    }
                    seen_vars = crate::pg::node_raw(bms_add_member(
                        sift_pg_base::pg::borrow::PgRef::from_raw(seen_vars.cast()),
                        bit,
                    )?);
                } else if !crate::plan::host::pg::target_member(n.cast(), tlist.cast())?.is_null() {
                    continue;
                }
                let mut list = sift_pg_base::pg::borrow::PgListRef::from_raw(tlist.cast());
                tlist_add(&mut list, copy_object(sift_pg_base::pg::borrow::PgRef::from_raw(n))?, None, false)?;
                tlist = list.as_ptr().cast();
            }
            Ok(tlist.cast())
        })
    }
}

pub unsafe extern "C" fn sift_agg_postgres_path(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut HostRelOptInfo,
    out: *mut c_void,
    target: *mut c_void,
    having: *mut c_void,
    groups: f64,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(ptr::null_mut(), || {
            (postgres_path_for(
                PgRef::from_raw(root.cast()),
                PgRef::from_raw(input_rel.cast()),
                PgRef::from_raw(out.cast()),
                PgRef::from_raw(target.cast()),
                PgRef::from_raw(having.cast()),
                groups,
                false,
            ))
            .map(|p| p.as_ptr().cast())
        })
    }
}

pub unsafe fn sift_agg_postgres_serial_path<'pg>(
    root: Option<PgRef<'pg, sys::PlannerInfo>>,
    input_rel: Option<PgRef<'pg, sys::RelOptInfo>>,
    out: Option<PgRef<'pg, sys::RelOptInfo>>,
    target: Option<PgRef<'pg, sys::PathTarget>>,
    having: Option<PgRef<'pg, sys::Node>>,
    groups: f64,
) -> crate::pg::NodeOpt<'pg> {
    unsafe { run_pg(None, || postgres_path_for(root, input_rel, out, target, having, groups, true)) }
}
pub unsafe fn sift_agg_price_distinct_sorts(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    out: Option<PgRef<'_, sys::RelOptInfo>>,
) {
    unsafe { run_pg((), || price_distinct_sorts_impl(root, out)) }
}
