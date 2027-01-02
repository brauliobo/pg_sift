//! Rust port of `sift_add_path` and planner path/cost/join leaves from `postgres/plan/path/cte.c`.

use crate::plan::host::pg::{ApDisabled, ApPathPrefix, ApSortCost, try_pg};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_sys::pg::{self as sys, NodeTag};

#[cfg(feature = "testing")]
#[repr(C)]
pub(crate) struct SiftPlanWork {
    pub joins: u64,
    pub specs: u64,
    pub legs: u64,
    pub btrees: u64,
    pub lateral_copies: u64,
    pub plan_passes: u64,
}

#[cfg(feature = "testing")]
unsafe extern "C" {
    pub(crate) static sift_plan_work: *mut SiftPlanWork;
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_add_path(rel: *mut sys::RelOptInfo, path: *mut sys::Path) {
    unsafe {
        if !sift_pg_sys::version::IS_PG19 && cfg!(feature = "host-pg") {
            // PG 17 disable_cost shift is handled only when disable_cost >= 1e9 and total_cost >= disable_cost.
            // On PG 18+, disabled_nodes is a separate field and add_path compares real costs directly.
            let _ = ();
        }
        sys::add_path(rel, path);
    }
}

pub(crate) fn add_path(rel: *mut PgNode, path: *mut PgNode) -> Result<(), SiftError> {
    try_pg(|| unsafe { sift_add_path(rel.cast(), path.cast()) })
}

pub(crate) fn add_partial_path(rel: *mut PgNode, path: *mut PgNode) -> Result<(), SiftError> {
    try_pg(|| unsafe { sys::add_partial_path(rel.cast(), path.cast()) })
}

pub(crate) fn cheapest(rel: *mut PgNode) -> Result<(), SiftError> {
    try_pg(|| unsafe { sys::set_cheapest(rel.cast()) })
}

pub(crate) fn sort_path(
    root: *mut PgNode,
    rel: *mut PgNode,
    path: *mut PgNode,
    keys: *mut PgNode,
    limit: f64,
) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe { sys::create_sort_path(root.cast(), rel.cast(), path.cast(), keys.cast(), limit).cast() })
}

pub(crate) fn incremental_sort(
    root: *mut PgNode,
    rel: *mut PgNode,
    path: *mut PgNode,
    keys: *mut PgNode,
    presorted: i64,
    limit: f64,
) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe {
        sys::create_incremental_sort_path(root.cast(), rel.cast(), path.cast(), keys.cast(), presorted as c_int, limit)
            .cast()
    })
}

pub(crate) fn project_path(
    root: *mut PgNode,
    rel: *mut PgNode,
    path: *mut PgNode,
    target: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe { sys::create_projection_path(root.cast(), rel.cast(), path.cast(), target.cast()).cast() })
}

pub(crate) fn subquery_path(
    root: *mut PgNode,
    rel: *mut PgNode,
    path: *mut PgNode,
    trivial: u64,
    keys: *mut PgNode,
    outer: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe {
        sys::create_subqueryscan_path(root.cast(), rel.cast(), path.cast(), trivial != 0, keys.cast(), outer.cast())
            .cast()
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn aggregate_path(
    root: *mut PgNode,
    rel: *mut PgNode,
    path: *mut PgNode,
    target: *mut PgNode,
    strategy: u64,
    group: *mut PgNode,
    qual: *mut PgNode,
    groups: f64,
) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe {
        let mut cc: sys::AggClauseCosts = core::mem::zeroed();
        sys::get_agg_clause_costs(root.cast(), sys::AggSplit(0), &mut cc);
        sys::create_agg_path(
            root.cast(),
            rel.cast(),
            path.cast(),
            target.cast(),
            sys::AggStrategy(strategy as u32),
            sys::AggSplit(0),
            group.cast(),
            qual.cast(),
            &cc,
            groups,
        )
        .cast()
    })
}

pub(crate) fn grouping_path(
    root: *mut PgNode,
    rel: *mut PgNode,
    path: *mut PgNode,
    having: *mut PgNode,
    strategy: u64,
    rollups: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe {
        let mut cc: sys::AggClauseCosts = core::mem::zeroed();
        sys::get_agg_clause_costs(root.cast(), sys::AggSplit(0), &mut cc);
        sys::create_groupingsets_path(
            root.cast(),
            rel.cast(),
            path.cast(),
            having.cast(),
            sys::AggStrategy(strategy as u32),
            rollups.cast(),
            &cc,
        )
        .cast()
    })
}

pub(crate) fn adjust_disabled(path: *mut PgNode, lhs: *mut PgNode, rhs: *mut PgNode) -> Result<(), SiftError> {
    unsafe { sift_pg_sys::version::path_adjust_disabled(path.cast(), lhs.cast(), rhs.cast()) };
    Ok(())
}

pub(crate) fn sort_operator(key: *mut PgNode, ty: u64) -> Result<u64, SiftError> {
    try_pg(|| unsafe { u64::from(sift_pg_sys::version::pathkey_sortop_call(key.cast(), ty as u32)) })
}

pub(crate) fn outer_nulling(root: *mut PgNode, var: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe { sift_pg_sys::version::phv_outer_nulling(root.cast(), var.cast()).cast() })
}

pub(crate) fn copy_custom(path: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe {
        let cp = path.cast::<sys::CustomPath>();
        let out = sys::palloc(size_of::<sys::CustomPath>()).cast::<sys::CustomPath>();
        ptr::copy_nonoverlapping(cp, out, 1);
        out.cast()
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn hashjoin_path(
    root: *mut PgNode,
    rel: *mut PgNode,
    kind: u64,
    outer: *mut PgNode,
    inner: *mut PgNode,
    extra: *mut PgNode,
    clauses: *mut PgNode,
    parallel: i64,
    aware: u64,
    restricts: *mut PgNode,
    required: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe {
        let mut ws: sys::JoinCostWorkspace = core::mem::zeroed();
        let jt = sys::JoinType(kind as u32);
        sys::initial_cost_hashjoin(
            root.cast(),
            &mut ws,
            jt,
            clauses.cast(),
            outer.cast(),
            inner.cast(),
            extra.cast(),
            parallel != 0,
        );
        sys::create_hashjoin_path(
            root.cast(),
            rel.cast(),
            jt,
            &mut ws,
            extra.cast(),
            outer.cast(),
            inner.cast(),
            aware != 0,
            restricts.cast(),
            required.cast(),
            clauses.cast(),
        )
        .cast()
    })
}

pub(crate) fn postgres_path(
    root: *mut PgNode,
    rel: *mut PgNode,
    input: *mut PgNode,
    target: *mut PgNode,
    keys: *mut PgNode,
    rows: f64,
) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe {
        crate::plan::rewrites::path_build::sift_agg_postgres_path(
            sift_pg_base::pg::borrow::PgRef::from_raw(root.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(rel.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(input.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(target.cast()),
            sift_pg_base::pg::borrow::PgRef::from_raw(keys.cast()),
            rows,
        )
        .cast()
    })
}

pub(crate) fn copy_path(path: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe {
        let sz = if (*path.cast::<sys::Node>()).type_ == NodeTag::T_CustomPath {
            size_of::<sys::CustomPath>()
        } else {
            size_of::<sys::GatherPath>()
        };
        let out = sys::palloc(sz);
        ptr::copy_nonoverlapping(path.cast::<u8>(), out.cast::<u8>(), sz);
        out.cast()
    })
}

pub(crate) fn sort_tle(clause: *mut PgNode, targets: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe { sys::get_sortgroupclause_tle(clause.cast(), targets.cast()).cast() })
}

pub(crate) fn restrict_info(root: *mut PgNode, expr: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe {
        sys::make_restrictinfo(
            root.cast(),
            expr.cast(),
            true,
            false,
            false,
            false,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
        .cast()
    })
}

pub(crate) fn join_clause(root: *mut PgNode, lhs: *mut PgNode, rhs: *mut PgNode) -> Result<u64, SiftError> {
    try_pg(|| unsafe { u64::from(sys::have_relevant_joinclause(root.cast(), lhs.cast(), rhs.cast())) })
}

pub(crate) fn index_operand(index: *mut PgNode, expr: *mut PgNode, column: i64) -> Result<u64, SiftError> {
    try_pg(|| unsafe { u64::from(sys::match_index_to_operand(expr.cast(), column as c_int, index.cast())) })
}

pub(crate) fn parallel_inner(paths: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe { sys::get_cheapest_parallel_safe_total_inner(paths.cast()).cast() })
}

pub(crate) fn compare_total(lhs: *mut PgNode, rhs: *mut PgNode) -> Result<i64, SiftError> {
    try_pg(|| unsafe { i64::from(sys::compare_path_costs(lhs.cast(), rhs.cast(), sys::CostSelector::TOTAL_COST)) })
}

pub(crate) fn compare_startup(
    lhs: *mut PgNode,
    rhs: *mut PgNode,
    fractional: u64,
    fraction: f64,
) -> Result<i64, SiftError> {
    try_pg(|| unsafe {
        i64::from(if fractional != 0 {
            sys::compare_fractional_path_costs(lhs.cast(), rhs.cast(), fraction)
        } else {
            sys::compare_path_costs(lhs.cast(), rhs.cast(), sys::CostSelector(0))
        })
    })
}

pub(crate) fn sort_cost(
    root: *mut PgNode,
    input: f64,
    rows: f64,
    width: i64,
    comparison: f64,
    memory: i64,
    limit: f64,
) -> Result<ApSortCost, SiftError> {
    try_pg(|| unsafe {
        let mut tmp: sys::Path = core::mem::zeroed();
        tmp.type_ = NodeTag::T_Path;
        sift_pg_sys::version::cost_internal_sort_call(
            &mut tmp,
            root.cast(),
            input,
            rows,
            width as c_int,
            comparison,
            memory as c_int,
            limit,
        );
        ApSortCost { startup: tmp.startup_cost, total: tmp.total_cost }
    })
}

pub(crate) fn disabled_sort_cost() -> Result<f64, SiftError> {
    Ok(unsafe { sift_pg_sys::version::sort_disabled_cost() })
}

pub(crate) fn unique_path(
    root: *mut PgNode,
    rel: *mut PgNode,
    path: *mut PgNode,
    info: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe {
        sift_pg_sys::version::create_unique_path_call(root.cast(), rel.cast(), path.cast(), info.cast()).cast()
    })
}

pub(crate) fn boolean_node(value: u64) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe { sys::makeBoolean(value != 0).cast() })
}

pub(crate) fn placeholder_eval(root: *mut PgNode, var: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe { (*sys::find_placeholder_info(root.cast(), var.cast())).ph_eval_at.cast() })
}

pub(crate) fn pathkeys_contained(keys: *mut PgNode, other: *mut PgNode) -> Result<u64, SiftError> {
    try_pg(|| unsafe { u64::from(sys::pathkeys_contained_in(keys.cast(), other.cast())) })
}

pub(crate) fn sort_pathkeys(
    root: *mut PgNode,
    clauses: *mut PgNode,
    targets: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe { sys::make_pathkeys_for_sortclauses(root.cast(), clauses.cast(), targets.cast()).cast() })
}

pub(crate) fn group_hashable(group: *mut PgNode) -> Result<u64, SiftError> {
    try_pg(|| unsafe { u64::from(sys::grouping_is_hashable(group.cast())) })
}

pub(crate) fn parallel_safe(root: *mut PgNode, node: *mut PgNode) -> Result<u64, SiftError> {
    try_pg(|| unsafe { u64::from(sys::is_parallel_safe(root.cast(), node.cast())) })
}

pub(crate) fn sort_expressions(clauses: *mut PgNode, targets: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe { sys::get_sortgrouplist_exprs(clauses.cast(), targets.cast()).cast() })
}

pub(crate) fn assign_group_ref(entry: *mut PgNode, targets: *mut PgNode) -> Result<u64, SiftError> {
    try_pg(|| unsafe { u64::from(sys::assignSortGroupRef(entry.cast(), targets.cast())) })
}

pub(crate) fn target_member(expr: *mut PgNode, targets: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe { sys::tlist_member(expr.cast(), targets.cast()).cast() })
}

pub(crate) fn group_sets(sets: *mut PgNode, distinct: u64, limit: i64) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe { sys::expand_grouping_sets(sets.cast(), distinct != 0, limit as c_int).cast() })
}

pub(crate) fn group_clause(refno: u64, clauses: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe { sys::get_sortgroupref_clause_noerr(refno as sys::Index, clauses.cast()).cast() })
}

pub(crate) fn deparse(expr: *mut PgNode, oid: u64, prefix: u64, implicit: u64) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe {
        let name = sys::get_rel_name(oid as u32);
        let ctx = sys::deparse_context_for(name, oid as u32);
        sys::deparse_expression(expr.cast(), ctx, prefix != 0, implicit != 0).cast()
    })
}

pub(crate) fn pathkeys_prefix(keys: *mut PgNode, other: *mut PgNode) -> Result<ApPathPrefix, SiftError> {
    try_pg(|| unsafe {
        let mut n: c_int = 0;
        let contained = sys::pathkeys_count_contained_in(keys.cast(), other.cast(), &mut n);
        ApPathPrefix { contained: u64::from(contained), prefix: i64::from(n) }
    })
}

pub(crate) fn equivalent_members(group: *mut PgNode, relid: i64) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe {
        let mut it: sys::EquivalenceMemberIterator = core::mem::zeroed();
        let mut ms: *mut sys::List = ptr::null_mut();
        sys::setup_eclass_member_iterator(&mut it, group.cast(), sys::bms_make_singleton(relid as c_int));
        loop {
            let em = sys::eclass_member_iterator_next(&mut it);
            if em.is_null() {
                break;
            }
            ms = sys::lappend(ms, em.cast());
        }
        ms.cast()
    })
}

pub(crate) fn left_join_paths(
    planner: *mut PgNode,
    left_rel: *mut PgNode,
    right_rel: *mut PgNode,
    info: *mut PgNode,
    ids: *mut PgNode,
) -> Result<(), SiftError> {
    try_pg(|| unsafe {
        let root = planner.cast::<sys::PlannerInfo>();
        let outer = left_rel.cast::<sys::RelOptInfo>();
        let inner = right_rel.cast::<sys::RelOptInfo>();
        let own = sys::copyObjectImpl(info.cast()).cast::<sys::SpecialJoinInfo>();
        let mut rlist: *mut sys::List = ptr::null_mut();
        (*own).min_lefthand = sys::bms_copy((*outer).relids);
        (*own).syn_lefthand = (*own).min_lefthand;
        let rel = sys::build_join_rel(root, ids.cast(), outer, inner, own, ptr::null_mut(), &mut rlist);
        sys::add_paths_to_joinrel(root, rel, outer, inner, sys::JoinType::JOIN_LEFT, own, rlist);
        sys::set_cheapest(rel);
    })
}

pub(crate) fn materialize_paths(
    planner: *mut PgNode,
    join_rel: *mut PgNode,
    inner_rel: *mut PgNode,
    extra: *mut PgNode,
    kind: u64,
    paths: *mut PgNode,
    count: i64,
) -> Result<(), SiftError> {
    try_pg(|| unsafe {
        let root = planner.cast::<sys::PlannerInfo>();
        let jr = join_rel.cast::<sys::RelOptInfo>();
        let ir = inner_rel.cast::<sys::RelOptInfo>();
        let ex = extra.cast::<sys::JoinPathExtraData>();
        let nin = count.max(0) as usize;
        let target_paths = paths.cast::<*const sys::NestPath>();
        let mut mat: *mut sys::List = ptr::null_mut();
        let mut list = (*jr).pathlist;
        let mut i = 0usize;
        while !list.is_null() && i < ((*list).length as usize) {
            let p = (*(*list).elements.add(i)).ptr_value.cast::<sys::Path>();
            let mut hit = false;
            for j in 0..nin {
                if p.cast_const() == (*target_paths.add(j)).cast::<sys::Path>() {
                    hit = true;
                    break;
                }
            }
            if hit {
                let nest = sys::palloc(size_of::<sys::NestPath>()).cast::<sys::NestPath>();
                ptr::copy_nonoverlapping(p.cast::<sys::NestPath>(), nest, 1);
                let inner_mat =
                    &raw mut (*sift_pg_sys::version::create_material_path_call(ir, (*nest).jpath.innerjoinpath)).path;
                let mut cost: sys::JoinCostWorkspace = core::mem::zeroed();
                (*nest).jpath.innerjoinpath = inner_mat;
                sift_pg_sys::version::initial_cost_materialized_nestloop_call(
                    root,
                    &mut cost,
                    sys::JoinType(kind as u32),
                    (*nest).jpath.outerjoinpath,
                    inner_mat,
                    ex,
                );
                sys::final_cost_nestloop(root, nest, &mut cost, ex);
                mat = sys::lappend(mat, nest.cast());
                list = sys::list_delete_nth_cell(list, i as c_int);
                (*jr).pathlist = list;
            } else {
                i += 1;
            }
        }
        if !mat.is_null() {
            for k in 0..((*mat).length as usize) {
                let p = (*(*mat).elements.add(k)).ptr_value.cast::<sys::Path>();
                sys::add_path(jr, p);
            }
            sys::list_free(mat);
        }
    })
}

pub(crate) fn count_join() -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    unsafe {
        if !sift_plan_work.is_null() {
            (*sift_plan_work).joins += 1;
        }
    }
    Ok(())
}

pub(crate) fn disabled_nodes(path: *mut PgNode) -> Result<u64, SiftError> {
    Ok(unsafe { sift_pg_sys::version::path_disabled_nodes(path.cast()) as u32 as u64 })
}

pub(crate) fn compare_disabled(lhs: *mut PgNode, rhs: *mut PgNode) -> Result<ApDisabled, SiftError> {
    unsafe {
        let a = sift_pg_sys::version::path_disabled_nodes(lhs.cast());
        let b = sift_pg_sys::version::path_disabled_nodes(rhs.cast());
        Ok(ApDisabled { more: u64::from(a > b), less: u64::from(a < b) })
    }
}

pub(crate) fn set_disabled(path: *mut PgNode, count: i64) -> Result<(), SiftError> {
    unsafe { sift_pg_sys::version::path_set_disabled_nodes(path.cast(), count as i32) };
    Ok(())
}

pub(crate) fn allow_materialize(extra: *mut PgNode) -> Result<u64, SiftError> {
    Ok(u64::from(unsafe { sift_pg_sys::version::nestloop_materialize_allowed(extra.cast()) }))
}

pub(crate) fn unique_subpath(path: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(unsafe { sift_pg_sys::version::unique_subpath(path.cast()).cast() })
}

pub(crate) fn join_type(kind: u64) -> Result<u64, SiftError> {
    let jt = sys::JoinType(kind as u32);
    let code = if jt == sys::JoinType::JOIN_INNER {
        0
    } else if jt == sys::JoinType::JOIN_LEFT {
        1
    } else if jt == sys::JoinType::JOIN_SEMI {
        2
    } else if jt == sys::JoinType::JOIN_ANTI {
        3
    } else {
        4
    };
    Ok(code)
}

pub(crate) fn pushed_down(info: *mut PgNode, ids: *mut PgNode) -> Result<u64, SiftError> {
    unsafe {
        let ri = &*info.cast::<sys::RestrictInfo>();
        Ok(u64::from(ri.is_pushed_down || !sys::bms_is_subset(ri.required_relids, ids.cast())))
    }
}

pub(crate) fn base_plan(
    query: *mut PgNode,
    text: *mut PgNode,
    options: i32,
    params: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    try_pg(|| unsafe {
        super::semi_hyb::sift_hybrid_plan_base(query.cast(), text.cast::<c_char>(), options, params.cast()).cast()
    })
}

pub(crate) fn walk_lookup_reads(ps: *mut PgNode, reads: *mut c_void) -> Result<bool, SiftError> {
    try_pg(|| unsafe { sys::planstate_tree_walker_impl(ps.cast(), Some(super::ap_j_ps_walk), reads) })
}
