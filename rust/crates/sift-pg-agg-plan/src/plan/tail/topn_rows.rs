#![cfg(feature = "host-pg")]
pub use super::topn_cost::rows_add_impl;
use super::topn_cost::{heap_fetch_cost, leading_attribute, offset_rows, rows_path, rows_scan_target};
use crate::hooks::projection_scan_offered;
use crate::hooks::{sift_agg_topn_bound, sift_agg_topn_explain, sift_is_score_expr};
use crate::ile::jsonb::strip_safe_json_casts;
use crate::ile::keys_src::{source_price, table_qual_cost_impl};
use crate::ile::safety::{planned_expr_may_raise_after_impl, planned_expression_raises};
use crate::ile::util::rel_row_frac_impl;
use crate::pg::{node_ptr, planner_list, planner_node, required_node};
use crate::plan::abi::rewrite::{
    AGG_REFUSE_JSON_ORDER, AGG_REFUSE_JSONB, AGG_REFUSE_TOPN_SHAPE, CAggPlan, CSiftAggCostIn, RELOPT_BASEREL,
    RELOPT_JOINREL, REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_VAR as TAG_VAR, SAGG_SRC_DIM, SIFT_AGG_ROWS_ALL,
    SIFT_AGG_SCORE_ATTNO, SIFT_OPEN_PART_OPS, SIFT_ROWS_MORSELS, agg_refused_at,
};
use crate::plan::bridge::pg::{
    bms_membership, bms_singleton_member, expr_type_mod_coll, lappend, list_copy_head, list_first, list_len, list_nth,
    list_ptrs, run_pg, tag_of,
};
use crate::plan::host::invoke::live;
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;

use crate::plan::bridge::pt::PtRestHost;
use crate::plan::host::pg::PathCandidate;
use crate::plan::host::pg::RelationPaths;
use sift_abi::{HostPlannerInfo, PgNode};
use sift_pg_base::pg::borrow::PgRefOpt as _;

use crate::plan::consts::SIFT_OPEN_OPS;
use crate::plan::cte::cols_api;
use crate::plan::host::client::read;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::host::{rewrite as nodes, snapshot};
use crate::plan::join::pg::{p_u64, u64_p};
use crate::plan::join::plan::lookup::join_rows_paths;
use crate::plan::join::search::exports::join_cut_rels;
use crate::plan::order::jsonb::json_cast_order_ok_impl;
use crate::plan::pb::cost_scan::{scan_cost, spec_ncols_read_rs};
use crate::plan::qual::filter::{compile_quals_impl, index_complete_impl};
use crate::plan::rewrites::partition::{add_rows_partition_paths_impl, partitioned_rel_ok_impl};
use crate::plan::rewrites::plan::index_owned_impl;
use crate::plan::rewrites::plan_compile::{compile_sort_key_impl, plan_rel_impl};
use crate::plan::tail::rows_out::rows_outputs_impl;
use crate::plan::tail::topk_hooks::{rows_count_of_impl, rows_k_of_impl};
use core::ffi::c_void;
use core::ptr;
use sift_cost::plan_cost::{RowsIndexWalkCostArgs, rows_index_walk_cost, rows_limit_skip_check, rows_served_asks};
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::exec_group_topk::CSiftAggTopKItem;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as sys;

fn rows_keys(ap: &mut CAggPlan) -> Result<bool, SiftError> {
    unsafe {
        let Some(query) = ap.inputs().planner.and_then(|r| r.parse()) else { return Ok(false) };
        let count = query.sort_clause().len();
        if count > snapshot::expression_limits().topk_items as usize {
            return Ok(false);
        }
        let has_win = query.has_window_funcs();
        let ties = query.limit_option() == sys::LimitOption::LIMIT_OPTION_WITH_TIES;
        for i in 0..count {
            let Some(query) = ap.inputs().planner.and_then(|r| r.parse()) else { return Ok(false) };
            let Some(sg) = query.sort_clause().get(i).and_then(|n| n.cast::<sys::SortGroupClause>()) else {
                return Ok(false);
            };
            let (sortop, nulls_first) = (sg.sortop(), sg.nulls_first());
            let e = crate::plan::host::pg::sort_expression(sg.as_ptr().cast(), query.target_list().as_ptr().cast())?;
            let mut key = CSiftAggCol::default();
            if tag_of(planner_node(&e)) == TAG_CONST
                || !PgRef::from_raw(e.cast()).map_or(Ok(false), |er| compile_sort_key_impl(ap, er, &mut key))?
                || (ap.spec.ntopk == 0 && !has_win && key.attno == SIFT_AGG_SCORE_ATTNO)
            {
                ap.spec.topk_ties = ap.spec.ntopk > 0;
                return Ok(ap.spec.topk_ties);
            }
            let idx = ap.spec.ntopk as usize;
            ap.spec.topk_item[idx] = CSiftAggTopKItem {
                pos: ap.spec.keys.count(),
                sortop,
                collid: expr_type_mod_coll(PgRef::from_raw(e))?.2,
                nulls_first,
            };
            sift_pg_base::pg::mcxt::with_current(|planner| ap.spec.keys.push(planner, key))?;
            ap.spec.ntopk += 1;
        }
        ap.spec.topk_ties = ties;
        Ok(true)
    }
}
pub fn sort_exprs_cost(root: PgRef<'_, sys::PlannerInfo>, rows: f64) -> Result<f64, SiftError> {
    let Some(query) = root.parse() else { return Ok(0.0) };
    let mut cost = 0.0f64;
    for sg in query.sort_clause().of::<sys::SortGroupClause>() {
        let e = crate::plan::host::pg::sort_expression(sg.as_ptr().cast(), query.target_list().as_ptr().cast())?;
        if tag_of(planner_node(&e)) == TAG_VAR {
            continue;
        }
        let (startup, per_tuple) = catalog::qual_cost(required_node(&e)?, root)?;
        cost += startup + per_tuple * rows;
    }
    Ok(cost)
}
fn rows_tests_ok(p: &CAggPlan) -> bool {
    if p.is_table || p.ops.is_null() {
        return false;
    }
    let o0 = nodes::store_ops(live!(p.ops.cast::<CSiftStoreOps>()));
    let o1 = nodes::features(live!(p.ops.cast::<CSiftStoreOps>()));
    o0[1] != 0 && ((o1[1] as u8) & SIFT_ROWS_MORSELS) != 0 && o0[2] != 0 && ((o1[2] >> 3) & 1) != 0
}
fn rows_served(ap: &CAggPlan) -> Result<bool, SiftError> {
    let asks =
        rows_served_asks(ap.spec.calls.count(), ap.spec.nderive, !ap.spec.ext.is_null(), ap.spec.text_indexoid != 0);
    // SAFETY: `ap.spec.ext` is null or a live `CSiftAggExt`.
    if let Some(x) = unsafe { ap.spec.ext.as_ref() }
        && x.unnest
        && (!x.row_tests || !rows_tests_ok(ap) || ap.spec.text_indexoid != 0)
    {
        return Ok(false);
    }
    if ap.ops.is_null() {
        return Ok(false);
    }
    let o0 = nodes::store_ops(live!(ap.ops.cast::<CSiftStoreOps>()));
    let o1 = nodes::features(live!(ap.ops.cast::<CSiftStoreOps>()));
    let ok_ord = o0[1] != 0 && ((o1[1] >> 8) & 1) != 0 && ((o1[1] as u8) & asks) == asks;
    if !ok_ord {
        return Ok(false);
    }
    if ap.spec.nderive == 0 && !ap.rows_from_store {
        return Ok(true);
    }
    let rel = plan_rel_impl(ap)?;
    Ok(crate::plan::qual::jsonb::eval::values_exact(Some(&rel))?)
}
fn rows_quals(ap: &mut CAggPlan) -> Result<bool, SiftError> {
    let seeded = ap.seed().is_none()
        && rows_tests_ok(ap)
        && crate::plan::unnest::exists::plan::unnest_exists_seed_inner(ap, None)?;
    if seeded {
        ap.use_seed();
    }
    let mut ok = compile_quals_impl(ap)?;
    if ok && seeded {
        ok = crate::plan::unnest::plan::unnest_ready_inner(ap)?;
    }
    if !ok {
        cols_api::single_refused_rs(ap.as_node_mut())?;
    }
    Ok(ok)
}
fn sorts_all(mut path: PgRef<'_, sys::Node>) -> bool {
    loop {
        let child = if let Some(p) = path.cast::<sys::ProjectionPath>() {
            p.subpath()
        } else if let Some(p) = path.cast::<sys::GatherMergePath>() {
            p.subpath()
        } else {
            return path.tag() == sys::NodeTag::T_SortPath;
        };
        let Some(child) = child else { return false };
        path = child.node();
    }
}
fn rows_quiet(ap: &mut CAggPlan) -> Result<bool, SiftError> {
    let mut out = [0u64; 2];
    {
        let ap_ro: &CAggPlan = ap;
        let _ext = PtRestHost::bind(|_, a, b, c, d, _, _| {
            let mut out = [0u64; 4];
            match d {
                7 if c == 1 => {
                    let mut is_max = false;
                    let ok = unsafe {
                        pg_try_call(|| sift_is_score_expr(node_ptr(a).cast(), b as u32, (&raw mut is_max).cast()))
                    }?;
                    out[0] = u64::from(ok && !is_max);
                }
                10 => {
                    out[0] = crate::pg::p2u(sift_pg_base::pg::borrow::PgRefOpt::as_ptr(strip_safe_json_casts(
                        Some(ap_ro),
                        planner_node(&node_ptr(a)),
                    )?))
                }
                11 => {
                    let node = node_ptr(a);
                    out[0] = u64::from(if b == 1 {
                        planned_expr_may_raise_after_impl(
                            required_node(&ap_ro.root.cast())?,
                            planner_node(&node),
                            None,
                        )?
                    } else {
                        planned_expression_raises(required_node(&ap_ro.root.cast())?, planner_node(&node))?
                    });
                }
                12 => {
                    let (_, per_tuple) =
                        catalog::qual_cost(required_node(&node_ptr(a))?, required_node(&ap_ro.root.cast())?)?;
                    let cpu_op = snapshot::planner_settings().operator_cost;
                    out[0] = u64::from(per_tuple > 10.0 * cpu_op);
                }
                13 => {
                    let lists = ap_ro.inputs().output.map(RelationPaths::new);
                    let in_order = lists.iter().flat_map(|lists| lists.paths().of::<sys::Path>()).any(|path| {
                        path.cast::<sys::CustomPath>().is_none()
                            && crate::plan::host::inspect::disabled(path) == 0
                            && !sorts_all(path.node())
                    });
                    out[0] = u64::from(in_order);
                }
                14 => {
                    let q = node_ptr(nodes::planner(ap_ro.inputs().planner)[0]);
                    let lead = ap_ro.spec.keys[ap_ro.spec.topk_item[0].pos as usize];
                    let sorted = list_copy_head(
                        crate::pg::opt_abi(
                            ap_ro.inputs().planner.and_then(|r| r.parse()).and_then(|q| q.sort_clause().node()),
                        ),
                        ap_ro.spec.ntopk,
                    )?;
                    let r0 = nodes::relation(ap_ro.inputs().base);
                    // SAFETY: `ap_ro.spec.ext` is null or a live `CSiftAggExt`.
                    let jrow = unsafe { ap_ro.spec.ext.as_ref() }.is_some_and(|x| x.jexpr_row);
                    out[0] = (q) as usize as u64;
                    out[1] = r0[3];
                    out[2] = (r0[0] & 0xFFFF)
                        | (u64::from(!ap_ro.text.is_null() && list_len(planner_node(&ap_ro.text_queries.cast())) == 1)
                            << 32)
                        | (u64::from(lead.derive == 0 && lead.src != SAGG_SRC_DIM) << 33)
                        | (u64::from(jrow) << 34)
                        | ((ap_ro.spec.ntopk as u64) << 40);
                    out[3] = (throwing::sort_expressions(
                        (sorted).as_ptr(),
                        read::query_target_list(planner_node(&q)).cast(),
                    )?) as usize as u64;
                }
                _ => {}
            }
            Ok(out)
        });
        let host = PtRestHost::new(&_ext);
        run_plan_tail_entry(30, &host, &[], &mut out)?;
    }
    ap.spec.rows_unbounded = out[1] != 0;
    Ok(out[0] != 0 || agg_refused_at(ap, AGG_REFUSE_TOPN_SHAPE, None))
}
pub fn rows_compile_impl(ap: &mut CAggPlan, k: u32) -> Result<bool, SiftError> {
    let topk_count =
        rows_count_of_impl(crate::pg::opt_abi(ap.inputs().planner.and_then(|r| r.parse())))?.as_ptr().cast();
    ap.reset_spec()?;
    ap.spec.rows = true;
    ap.spec.topk = k;
    ap.spec.topk_count = topk_count;
    ap.reset_registry()?;
    Ok(!ap.ops.is_null()
        && index_complete_impl(ap)?
        && rows_keys(ap)?
        && rows_outputs_impl(ap)?
        && rows_quals(ap)?
        && rows_quiet(ap)?
        && rows_served(ap)?
        && (!crate::plan::qual::jsonb::eval::json_type_clash(&ap.spec)? || agg_refused_at(ap, AGG_REFUSE_JSONB, None))
        && (json_cast_order_ok_impl(ap)? || agg_refused_at(ap, AGG_REFUSE_JSON_ORDER, None)))
}
pub fn rows_index_price_impl(
    planner: PgRef<'_, sys::PlannerInfo>,
    base: PgRef<'_, sys::RelOptInfo>,
    index: PgRef<'_, sys::IndexOptInfo>,
    spec: &CSiftAggSpec,
    open: &mut f64,
    scan: &mut f64,
    walks: &mut bool,
) -> Result<f64, SiftError> {
    let ix_oid = index.indexoid();
    let (root, rel, ix) = (planner.as_ptr(), base.as_ptr().cast(), index.as_ptr());
    let walk = crate::ile::util::order_callback(ix_oid, false, |ops| ops.walk_rows)?;
    let can_walk = walk.is_some();
    let r3 = nodes::relation_cost(Some(base));
    let (rows, tuples) = (f64::from_bits(r3[0]), f64::from_bits(r3[1]));
    let walked = if let Some(walk) = walk {
        let sel = (rows / tuples.max(1.0)).max(1e-9);
        // SAFETY: the callback reads the live scan specification.
        unsafe { pg_try_call(|| walk(spec, sel))? }
    } else {
        -1.0
    };
    let scan_rel = crate::plan::host::pg::make_or_copy(26, rel)?;
    set::rel_target(required_node(&scan_rel)?, rows_scan_target(base, Some(index), spec)?);
    let vqual = spec.vqual;
    // SAFETY: the planner state, the copied relation, its index and the spec's vector quals are live.
    let (planner_root, priced, priced_index, vquals) = unsafe {
        let priced = PgRef::from_raw(scan_rel.cast());
        (PgRef::from_raw(root.cast()), priced, PgRef::from_raw(ix.cast()), PgRef::from_raw(vqual.cast()))
    };
    (*open, *scan) = crate::plan::pb::price_bytes::scan_price_rs(planner_root, priced, priced_index, 0, vquals)?;
    let hf = if walked >= 0.0 { heap_fetch_cost(base, walked.min(tuples))? } else { 0.0 };
    let cpu_op = snapshot::planner_settings().operator_cost;
    let (fed, nscan, nwalks) = rows_index_walk_cost(RowsIndexWalkCostArgs {
        walked,
        tuples,
        rel_rows: rows,
        open_cost: *open,
        base_scan_cost: *scan,
        heap_fetch_cost: hf,
        can_walk,
        open_part_ops: SIFT_OPEN_PART_OPS,
        cpu_op_cost: cpu_op,
    });
    *scan = nscan;
    *walks = nwalks;
    Ok(fed)
}
fn rows_table_scan(ap: &mut CAggPlan, relid: u32, k: u32, scan: &mut f64) -> Result<bool, SiftError> {
    if !cols_api::plan_table_rs(ap, relid)? || !rows_compile_impl(ap, k)? {
        return Ok(false);
    }
    let root = ap.root.cast::<c_void>();
    let rel = ap.inputs().base;
    let r0 = nodes::relation(rel);
    let r3 = nodes::relation_cost(rel);
    let lead = leading_attribute(ap, true)?;
    let cpu_op = snapshot::planner_settings().operator_cost;
    // SAFETY: `root` is a live `PlannerInfo` and `ap.spec.vqual` is NIL or a live list.
    let (qual_row, f_prune) = unsafe {
        let qual_row = table_qual_cost_impl(
            sift_pg_base::pg::planner::live(root)?,
            relid as u32,
            PgListRef::from_raw(ap.spec.vqual.cast()),
        )?;
        let f_prune = crate::plan::pb::price::clause_prune_rs(
            PgRef::from_raw(root.cast()),
            rel.map_or(PgListRef::NIL, |r| r.baserestrictinfo()),
            lead as i16,
        )?;
        (qual_row, f_prune)
    };
    let in_c = CSiftAggCostIn {
        open: SIFT_OPEN_OPS * cpu_op,
        qual_row,
        tuples: f64::from_bits(r3[1]),
        rows: f64::from_bits(r3[0]),
        pages: rel.map_or(0.0, |r| f64::from(r.pages())),
        f_prune,
        row_frac: rel_row_frac_impl(ap.relid)?,
        groups: f64::from(k),
        f_join: 0.0,
        ncols_read: spec_ncols_read_rs(&ap.spec)?,
        natts: ((r0[0] >> 32) & 0xFFFF) as i16 as i32,
    };
    *scan = scan_cost(&in_c).total;
    Ok(true)
}
fn rows_rel_path<'a>(
    planner: PgRef<'_, sys::PlannerInfo>,
    base: PgRef<'_, sys::RelOptInfo>,
    output: PgRef<'a, sys::RelOptInfo>,
    k: u32,
    from_store: bool,
) -> Result<Option<PathCandidate<'a>>, SiftError> {
    let Some(query) = planner.parse() else { return Ok(None) };
    let relid = planner.rte(base.relid() & 0xffff).map_or(0, |entry| entry.relid());
    let rows = base.rows();
    let limit = f64::from(k) - offset_rows(query);
    let topk_lim = snapshot::expression_limits().topk_k as u32;
    let has_win = query.has_window_funcs();
    if rows_limit_skip_check(k, SIFT_AGG_ROWS_ALL, topk_lim, limit, rows, has_win) {
        return Ok(None);
    }
    let mut scan = 0.0f64;
    let plan = |oid| {
        let mut p = CAggPlan::for_relation(planner, base, output);
        p.relid = oid;
        p.score_ok = true;
        p.rows_from_store = from_store;
        p
    };
    if crate::ile::util::rel_owned_impl(relid, true)? {
        let mut p = plan(relid);
        return if rows_table_scan(&mut p, relid, k, &mut scan)? {
            rows_path((planner, output), &mut p, k, rows, scan, rows, PgListRef::NIL, 0.0, 0.0).map(Some)
        } else {
            Ok(None)
        };
    }
    let mut best: Option<PathCandidate<'a>> = None;
    for ix in base.indexlist().of::<sys::IndexOptInfo>() {
        if !index_owned_impl(Some(ix))? {
            continue;
        }
        let ix_oid = ix.indexoid();
        let mut p = plan(ix_oid);
        p.index = ix.as_ptr().cast();
        let irel = crate::plan::host::pg::index_open(u64::from(ix_oid), sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        cols_api::plan_index_rs(&mut p, unsafe { &*irel.cast::<sift_abi::HostRel>() })?;
        let ok = rows_compile_impl(&mut p, k)?;
        let _ = crate::plan::host::pg::index_close(irel, sift_pg_base::pg::LockMode::NO_LOCK)?;
        if !ok {
            continue;
        }
        let (mut open, mut walks) = (0.0f64, false);
        let fed = rows_index_price_impl(planner, base, ix, &p.spec, &mut open, &mut scan, &mut walks)?;
        let path = rows_path((planner, output), &mut p, k, rows, scan, fed, PgListRef::NIL, 0.0, 0.0)?;
        if best.as_ref().is_none_or(|old| path.path().total_cost() < old.path().total_cost()) {
            best = Some(path);
        }
    }
    Ok(best)
}
fn rebind_path_parent(mut base: PgRef<'_, sys::Path>, rel: PgRef<'_, sys::RelOptInfo>) {
    loop {
        set::path_parent(base, Some(rel), None);
        let path = base.node();
        let child = if let Some(p) = path.cast::<sys::ProjectionPath>() {
            p.subpath()
        } else if let Some(p) = path.cast::<sys::IncrementalSortPath>() {
            p.spath().subpath()
        } else {
            path.cast::<sys::SortPath>().and_then(|s| s.subpath())
        };
        let Some(child) = child else { break };
        base = child;
    }
}
pub fn add_rows_paths_impl(
    planner: PgRef<'_, sys::PlannerInfo>,
    input: PgRef<'_, sys::RelOptInfo>,
    output: PgRef<'_, sys::RelOptInfo>,
) -> Result<(), SiftError> {
    let root = planner.as_ptr().cast::<PgNode>();
    let input_rel = input.as_ptr().cast();
    let output_rel = output.as_ptr().cast::<PgNode>();
    let f = nodes::query(planner.parse())[0];
    let b = |bit: u32| ((f >> bit) & 1) != 0;
    if b(13) && b(14) && ((b(12) && !b(5)) || b(8)) {
        crate::plan::pb::refuse::arm_refused_rs(
            "topn",
            AGG_REFUSE_TOPN_SHAPE,
            Some("the query has DISTINCT or a set operation"),
            false,
            0.0,
        )?;
        return Ok(());
    }
    let k = rows_k_of_impl(crate::pg::opt_abi(planner.parse()))?;
    if k == 0 || b(1) || b(9) || b(10) || b(4) || b(5) || b(8) || b(17) {
        return Ok(());
    }
    if bms_membership(planner.all_baserels()) == 2 {
        let join = if b(3) { catalog::join_rel(root, planner.all_query_rels().as_ptr().cast())? } else { input_rel };
        // SAFETY: `join` is null or a live `RelOptInfo` from the planner; `cut` is a live `Bitmapset`.
        unsafe {
            if let Some(jr) = PgRef::<sys::RelOptInfo>::from_raw(join.cast())
                && ((nodes::relation(Some(jr))[0] >> 16) & 0xFF) as u32 == RELOPT_JOINREL
            {
                let cut = join_cut_rels(u64_p(root), u64_p(output_rel))?;
                set::rel_target(
                    required_node(&output_rel)?,
                    nodes::upper_target(crate::pg::required_node(&root.cast())?, snapshot::planner_constants().ordered),
                );
                join_rows_paths(
                    planner.node(),
                    jr.node(),
                    output.node(),
                    k,
                    sift_pg_base::pg::borrow::PgSet::from_raw(p_u64(cut)),
                )?;
            }
        }
        return Ok(());
    }
    let rel = crate::plan::host::pg::base_rel(root, (bms_singleton_member(planner.all_baserels())? as u64) as i64)?
        .cast::<sift_abi::HostRelOptInfo>();
    // SAFETY: `base_rel` returns null or a live `RelOptInfo` owned by `planner`.
    let Some(base) = (unsafe {
        if rel.cast::<sift_pg_sys::pg::RelOptInfo>().as_ref().is_some_and(projection_scan_offered) {
            return Ok(());
        }
        PgRef::from_raw(rel.cast())
    }) else {
        return Ok(());
    };
    if partitioned_rel_ok_impl(Some(planner), Some(base))? {
        if b(3) {
            return Ok(());
        }
        set::rel_target(
            required_node(&output_rel)?,
            nodes::upper_target(crate::pg::required_node(&root.cast())?, snapshot::planner_constants().ordered),
        );
        return add_rows_partition_paths_impl(Some(planner), Some(base), Some(output), k);
    }
    if !crate::ile::keys_src::base_rel_ok_impl(planner, base)? {
        return Ok(());
    }
    set::rel_target(
        required_node(&output_rel)?,
        nodes::upper_target(crate::pg::required_node(&root.cast())?, snapshot::planner_constants().ordered),
    );
    if let Some(path) = rows_rel_path(planner, base, output, k, false)? {
        let mut lists = RelationPaths::new(path.owner());
        path.publish(&mut lists)?;
    }
    Ok(())
}
pub extern "C" fn sift_agg_rows_explain(es: Option<&mut sift_abi::PgExplainState>, spec: Option<&CSiftAggSpec>) {
    unsafe {
        run_pg((), || {
            let (Some(es), Some(sp)) = (es, spec) else { return Ok(()) };
            let bound = if !sp.topk_count.is_null() {
                let tc = sp.topk_count;
                ({
                    let arg0 = list_first(planner_list(&tc.cast())).as_ptr().cast();
                    let arg1 = list_nth(planner_list(&tc.cast()), 1).as_ptr().cast();
                    pg_try_call(|| sift_agg_topn_bound(arg0, arg1))?
                } as i64 as u64) as i64
            } else if sp.topk == SIFT_AGG_ROWS_ALL {
                -2
            } else {
                i64::from(sp.topk)
            };
            sift_agg_topn_explain(
                es,
                PgListRef::from_raw(sp.topn_desc.cast()),
                bound as i64,
                sp.topk_ties,
                sp.topk_ties,
            )?;
            let mut aggs = ptr::null_mut::<PgNode>();
            for agg in list_ptrs(sp.agg_desc.cast()) {
                aggs = (lappend(
                    PgListRef::from_raw(aggs.cast()),
                    (nodes::string_value(PgRef::from_raw(agg.cast())).as_ptr()) as usize as u64,
                )?)
                .as_ptr()
                .cast();
            }
            if !aggs.is_null() {
                let _ = crate::plan::host::pg::explain_list(
                    ptr::from_mut(es).cast(),
                    b"Aggregates\0".as_ptr() as *mut PgNode,
                    aggs.cast(),
                )?;
            }
            Ok(())
        });
    }
}
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_agg_rows_source_scan_price(
    root: Option<PgRef<'_, HostPlannerInfo>>,
    rel: Option<PgRef<'_, sys::RelOptInfo>>,
    s: Option<&crate::ile::keys_src::CSiftAggRelSource>,
    spec: Option<&CSiftAggSpec>,
    open: Option<&mut f64>,
    total: Option<&mut f64>,
) {
    unsafe {
        run_pg((), || {
            let (Some(s), Some(open), Some(total)) = (s, open, total) else { return Ok(()) };
            let scan_rel = crate::plan::host::pg::make_or_copy(26, rel.as_ptr().cast())?;
            if let Some(sp) = spec.filter(|sp| sp.rows) {
                let Some(base) = rel else { return Ok(()) };
                let ix = node_ptr(nodes::relation_source(PgRef::from_raw(ptr::from_ref(s).cast_mut().cast()))[2]);
                set::rel_target(required_node(&scan_rel)?, rows_scan_target(base, PgRef::from_raw(ix.cast()), sp)?);
            }
            let (root, scan_rel) =
                (sift_pg_base::pg::planner::live(root.as_ptr())?, sift_pg_base::pg::planner::live(scan_rel)?);
            (*open, *total) = source_price(root, scan_rel, s, 0, false)?;
            Ok(())
        });
    }
}
pub extern "C" fn sift_agg_rows_index_price(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    rel: Option<PgRef<'_, sys::RelOptInfo>>,
    ix: Option<PgRef<'_, sift_pg_sys::pg::IndexOptInfo>>,
    spec: Option<&CSiftAggSpec>,
    open: Option<&mut f64>,
    scan: Option<&mut f64>,
    walks: Option<&mut bool>,
) -> f64 {
    unsafe {
        run_pg(0.0, || {
            let (Some(planner), Some(base), Some(index), Some(sp), Some(open), Some(scan)) =
                (root, rel, ix, spec, open, scan)
            else {
                return Ok(0.0);
            };
            let (mut o, mut sc, mut w) = (*open, *scan, false);
            let fed = rows_index_price_impl(planner, base, index, sp, &mut o, &mut sc, &mut w)?;
            *open = o;
            *scan = sc;
            if let Some(walks) = walks {
                *walks = w;
            }
            Ok(fed)
        })
    }
}
pub extern "C" fn sift_agg_rows_store_path(
    root: Option<PgRef<'_, HostPlannerInfo>>,
    rel: Option<PgRef<'_, sift_abi::HostRelOptInfo>>,
) -> *mut sift_pg_sys::pg::Path {
    unsafe {
        run_pg(ptr::null_mut(), || {
            let (ru, relu) = (root.as_ptr(), rel.as_ptr());
            let parse = read::planner_parse(planner_node(&ru.cast())).cast::<c_void>();
            let f = nodes::query(PgRef::from_raw(parse.cast()))[0];
            let b = |bit: u32| ((f >> bit) & 1) != 0;
            if !b(13) || b(4) || b(17) {
                return Ok(ptr::null_mut());
            }
            let kind = ((nodes::relation(PgRef::from_raw(relu.cast()))[0] >> 16) & 0xFF) as u32;
            if kind == RELOPT_JOINREL {
                if b(3) {
                    return Ok(ptr::null_mut());
                }
                let tmp = crate::plan::host::pg::make_or_copy(26, relu.cast())?;
                let temporary = sift_pg_base::pg::planner::live(tmp)?;
                set::clear_paths(temporary);
                let cut = join_cut_rels(u64_p(ru), u64_p(relu))?;
                if let (Some(rr), Some(jr), Some(or)) =
                    (PgRef::from_raw(ru.cast()), PgRef::from_raw(relu.cast()), PgRef::from_raw(tmp.cast()))
                {
                    join_rows_paths(
                        rr,
                        jr,
                        or,
                        SIFT_AGG_ROWS_ALL,
                        sift_pg_base::pg::borrow::PgSet::from_raw(p_u64(cut)),
                    )?;
                }
                let mut lists = RelationPaths::new(temporary);
                let Some((index, _)) = lists
                    .paths()
                    .indexed::<sys::Path>()
                    .min_by(|(_, left), (_, right)| left.total_cost().total_cmp(&right.total_cost()))
                else {
                    return Ok(ptr::null_mut());
                };
                let best = lists.detach(index)?;
                rebind_path_parent(best.path(), sift_pg_base::pg::planner::live(relu)?);
                return Ok(best.into_raw().cast());
            }
            let (Some(planner), Some(base)) = (PgRef::from_raw(ru.cast()), PgRef::from_raw(relu.cast())) else {
                return Ok(ptr::null_mut());
            };
            if kind != RELOPT_BASEREL || !crate::ile::keys_src::base_rel_ok_impl(planner, base)? {
                return Ok(ptr::null_mut());
            }
            rows_rel_path(planner, base, base, SIFT_AGG_ROWS_ALL, true)
                .map(|p| p.map_or(ptr::null_mut(), |p| p.into_raw().cast()))
        })
    }
}
