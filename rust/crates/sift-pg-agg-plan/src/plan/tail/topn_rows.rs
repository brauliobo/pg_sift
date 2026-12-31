#![cfg(feature = "host-pg")]
pub use super::topn_cost::rows_add_impl;
use super::topn_cost::{heap_fetch_cost, offset_rows, rows_path, rows_scan_target, store_lead_att};
use crate::hooks::projection_scan_offered;
use crate::hooks::{sift_agg_topn_bound, sift_agg_topn_explain, sift_is_score_expr, sift_store_order_ops};
use crate::ile::jsonb::strip_safe_json_casts;
use crate::ile::keys_src::{sift_agg_table_qual_cost, source_price};
use crate::ile::safety::agg_planned_expr_may_raise;
use crate::ile::safety::agg_planned_qual_may_raise;
use crate::ile::util::rel_row_frac_impl;
use crate::plan::abi::rewrite::{
    AGG_REFUSE_JSON_ORDER, AGG_REFUSE_JSONB, AGG_REFUSE_NONE, AGG_REFUSE_TOPN_SHAPE, CAggPlan, CSiftAggCostIn,
    RELOPT_BASEREL, RELOPT_JOINREL, REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_CUSTOM_PATH as TAG_CUSTOM_PATH,
    REWRITE_TAG_GATHER_MERGE_PATH as TAG_GATHER_MERGE_PATH, REWRITE_TAG_INCSORT_PATH as TAG_INCSORT_PATH,
    REWRITE_TAG_PROJ_PATH as TAG_PROJ_PATH, REWRITE_TAG_SORT_PATH as TAG_SORT_PATH, REWRITE_TAG_VAR as TAG_VAR,
    SAGG_SRC_DIM, SIFT_AGG_ARM_TOPN, SIFT_AGG_ROWS_ALL, SIFT_AGG_SCORE_ATTNO, SIFT_OPEN_PART_OPS, SIFT_ROWS_MORSELS,
    agg_refused_at, zero_spec,
};
use crate::plan::bridge::pg::{
    bms_membership, bms_singleton_member, expr_type_mod_coll, lappend, list_copy_head, list_first, list_len, list_nth,
    list_ptrs, run_pg, tag_of,
};
use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::SIFT_OPEN_OPS;
use crate::plan::cte::cols_api;
use crate::plan::host::client::{field_pointer, read};
use crate::plan::host::fields::FD_SIFTORDEROPS_WALK_ROWS;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::host::{invoke, rewrite as nodes, snapshot};
use crate::plan::join::pg::{p_u64, u64_pm};
use crate::plan::join::plan::lookup::join_rows_paths;
use crate::plan::join::search::exports::{agg_spec_ext, join_cut_rels};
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
use sift_pg_base::guard;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, pg_try_call};
use sift_plan_ir::pg_ast::PgPtr;
fn rows_keys(ap: &mut CAggPlan) -> Result<bool, SiftError> {
    let parse = crate::pg::node_ptr(nodes::planner(ap.root.cast())[0]);
    let q0 = nodes::query(parse);
    let sc = read::query_sort_clause(parse).cast::<c_void>();
    let max_items = snapshot::expression_limits().topk_items as i32;
    if list_len(sc.cast()) > max_items {
        return Ok(false);
    }
    // SAFETY: `McxtRef::from_raw(NULL)` represents the current planner memory context.
    let planner = unsafe { sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut()) };
    let has_win = ((q0[0] >> 3) & 1) != 0;
    let q0_3 = crate::pg::node_ptr(q0[3]);
    for sgc in list_ptrs(sc.cast()) {
        let sgc_u = crate::plan::join::pg::u64_p(sgc);
        let e = throwing::sort_expression(sgc_u, q0_3)?;
        let mut key = CSiftAggCol::default();
        if tag_of(e) == TAG_CONST
            || !unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(e.cast()) }
                .map_or(Ok(false), |er| compile_sort_key_impl(ap, er, &mut key))?
            || (ap.spec.ntopk == 0 && !has_win && key.attno == SIFT_AGG_SCORE_ATTNO)
        {
            ap.spec.topk_ties = ap.spec.ntopk > 0;
            return Ok(ap.spec.topk_ties);
        }
        let sg = nodes::sort_group(sgc_u);
        let idx = ap.spec.ntopk as usize;
        ap.spec.topk_item[idx] = CSiftAggTopKItem {
            pos: ap.spec.keys.count(),
            sortop: sg[2] as u32,
            collid: expr_type_mod_coll(e)?.2,
            nulls_first: (sg[3] & 1) != 0,
        };
        // SAFETY: `ap.spec.keys` is owned by `ap` in the current planner context.
        unsafe { ap.spec.keys.push(planner, key)? };
        ap.spec.ntopk += 1;
    }
    ap.spec.topk_ties = ((q0[0] >> 19) & 1) != 0;
    Ok(true)
}
pub(crate) fn sort_exprs_cost(root: PgPtr, rows: f64) -> Result<f64, SiftError> {
    let parse = read::planner_parse(root.node()).cast::<c_void>();
    let tl = read::query_target_list(parse).cast::<c_void>();
    let mut cost = 0.0f64;
    for sgc in list_ptrs(read::query_sort_clause(parse).cast()) {
        let e = throwing::sort_expression(crate::plan::join::pg::u64_p(sgc), tl.cast())?;
        if tag_of(e) == TAG_VAR {
            continue;
        }
        let qc = catalog::qual_cost(e, root.node())?;
        cost += f64::from_bits(qc.0) + f64::from_bits(qc.1) * rows;
    }
    Ok(cost)
}
fn rows_tests_ok(p: &CAggPlan) -> bool {
    if p.is_table || p.ops.is_null() {
        return false;
    }
    let o0 = nodes::store_ops(p.ops.cast());
    let o1 = nodes::features(p.ops.cast());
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
    let o0 = nodes::store_ops(ap.ops.cast());
    let o1 = nodes::features(ap.ops.cast());
    let ok_ord = o0[1] != 0 && ((o1[1] >> 8) & 1) != 0 && ((o1[1] as u8) & asks) == asks;
    if !ok_ord {
        return Ok(false);
    }
    if ap.spec.nderive == 0 && !ap.rows_from_store {
        return Ok(true);
    }
    let rel = plan_rel_impl(ap)?;
    Ok(crate::plan::qual::jsonb::eval::values_exact((&raw const rel).cast())?)
}
fn rows_quals(ap: &mut CAggPlan) -> Result<bool, SiftError> {
    let seeded = ap.xseed.is_null()
        && rows_tests_ok(ap)
        && unsafe { crate::plan::unnest::exists::plan::unnest_exists_seed_inner(ap, ptr::null_mut()) }?;
    if seeded {
        ap.spec.ext = ap.xseed;
    }
    let mut ok = compile_quals_impl(ap)?;
    if ok && seeded {
        ok = unsafe { crate::plan::unnest::plan::unnest_ready_inner(ap) }?;
    }
    if !ok {
        cols_api::single_refused_rs(ptr::from_mut(ap).cast())?;
    }
    Ok(ok)
}
fn sorts_all(mut path: PgPtr) -> bool {
    loop {
        let t = tag_of(path.node());
        if t == TAG_PROJ_PATH || t == TAG_GATHER_MERGE_PATH {
            path = PgPtr::new(crate::pg::node_ptr(nodes::path_children(path.cast())[0]));
        } else {
            return t == TAG_SORT_PATH;
        }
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
                        pg_try_call(|| {
                            sift_is_score_expr(crate::pg::node_ptr(a).cast(), b as u32, (&raw mut is_max).cast())
                        })
                    }?;
                    out[0] = u64::from(ok && !is_max);
                }
                10 => {
                    out[0] = strip_safe_json_casts(ptr::from_ref(ap_ro).cast_mut().cast(), crate::pg::node_ptr(a))?
                        as usize as u64
                }
                11 => {
                    let f = if b == 1 {
                        agg_planned_qual_may_raise as *mut sift_abi::PgNode
                    } else {
                        agg_planned_expr_may_raise as *mut sift_abi::PgNode
                    };
                    out[0] = invoke::bool_ptr_ptr(f, ap_ro.root.cast(), crate::pg::node_ptr(a))?;
                }
                12 => {
                    let qc = catalog::qual_cost(crate::pg::node_ptr(a), ap_ro.root.cast())?;
                    let cpu_op = snapshot::planner_settings().operator_cost;
                    out[0] = u64::from(f64::from_bits(qc.1) > 10.0 * cpu_op);
                }
                13 => {
                    let mut in_order = false;
                    for path in list_ptrs(read::relopt_pathlist(ap_ro.out).cast()) {
                        if tag_of(path) != TAG_CUSTOM_PATH
                            && catalog::disabled(path)? == 0
                            && !sorts_all(PgPtr::new(path))
                        {
                            in_order = true;
                        }
                    }
                    out[0] = u64::from(in_order);
                }
                14 => {
                    let q = crate::pg::node_ptr(nodes::planner(ap_ro.root.cast())[0]);
                    let lead = ap_ro.spec.keys[ap_ro.spec.topk_item[0].pos as usize];
                    let sorted = list_copy_head(read::query_sort_clause(q).cast(), ap_ro.spec.ntopk)?;
                    let r0 = nodes::relation(ap_ro.rel.cast());
                    // SAFETY: `ap_ro.spec.ext` is null or a live `CSiftAggExt`.
                    let jrow = unsafe { ap_ro.spec.ext.as_ref() }.is_some_and(|x| x.jexpr_row);
                    out[0] = (q) as usize as u64;
                    out[1] = r0[3];
                    out[2] = (r0[0] & 0xFFFF)
                        | (u64::from(!ap_ro.text.is_null() && list_len(ap_ro.text_queries.cast()) == 1) << 32)
                        | (u64::from(lead.derive == 0 && lead.src != SAGG_SRC_DIM) << 33)
                        | (u64::from(jrow) << 34)
                        | ((ap_ro.spec.ntopk as u64) << 40);
                    out[3] = (throwing::sort_expressions(sorted, read::query_target_list(q).cast())?) as usize as u64;
                }
                _ => {}
            }
            Ok(out)
        });
        let host = PtRestHost::new(&_ext);
        run_plan_tail_entry(30, &host, &[], &mut out)?;
    }
    ap.spec.rows_unbounded = out[1] != 0;
    Ok(out[0] != 0 || agg_refused_at(ap, AGG_REFUSE_TOPN_SHAPE, ptr::null_mut()))
}
pub fn rows_compile_impl(ap: &mut CAggPlan, k: u32) -> Result<bool, SiftError> {
    let parse = crate::pg::node_ptr(nodes::planner(ap.root.cast())[0]);
    let ext = agg_spec_ext(ap)?;
    let jmem = ap.spec.jmembers;
    ap.spec = zero_spec();
    ap.spec.relid = ap.relid;
    ap.spec.is_table = ap.is_table;
    ap.spec.rows = true;
    ap.spec.topk = k;
    ap.spec.topk_count = rows_count_of_impl(PgPtr::new(parse))?.cast();
    ap.spec.ext = ext.cast();
    ap.spec.jmembers = jmem;
    ap.freg = u2p(invoke::new_registry()?);
    ap.why = AGG_REFUSE_NONE;
    ap.why_at = ptr::null_mut();
    Ok(!ap.ops.is_null()
        && index_complete_impl(ap)?
        && rows_keys(ap)?
        && rows_outputs_impl(ap)?
        && rows_quals(ap)?
        && rows_quiet(ap)?
        && rows_served(ap)?
        && (!crate::plan::qual::jsonb::eval::json_type_clash(&ap.spec)?
            || agg_refused_at(ap, AGG_REFUSE_JSONB, ptr::null_mut()))
        && (unsafe { json_cast_order_ok_impl(ap) }? || agg_refused_at(ap, AGG_REFUSE_JSON_ORDER, ptr::null_mut())))
}
pub(crate) fn rows_index_price_impl(
    root: PgPtr,
    rel: PgPtr,
    ix: PgPtr,
    spec: &CSiftAggSpec,
    open: &mut f64,
    scan: &mut f64,
    walks: &mut bool,
) -> Result<f64, SiftError> {
    let ix_oid = nodes::index(ix.node().cast_const().cast())[0] as u32;
    let ord = unsafe { pg_try_call(|| sift_store_order_ops(ix_oid, false)) }?.cast_mut().cast::<sift_abi::PgNode>();
    let walk_fn: *mut sift_abi::PgNode =
        if !ord.is_null() { field_pointer(ord, FD_SIFTORDEROPS_WALK_ROWS) } else { ptr::null_mut() };
    let can_walk = !walk_fn.is_null();
    let r3 = nodes::relation_cost(rel.node());
    let (rows, tuples) = (f64::from_bits(r3[0]), f64::from_bits(r3[1]));
    let walked = if can_walk {
        let sel = (rows / tuples.max(1.0)).max(1e-9);
        f64::from_bits(invoke::f64_ptr_f64(walk_fn, ptr::from_ref(spec).cast_mut().cast(), sel.to_bits())?)
    } else {
        -1.0
    };
    let scan_rel = crate::plan::host::pg::make_or_copy(26, rel.node())?;
    set::rel_target(scan_rel, rows_scan_target(rel, ix, spec)?);
    let vqual = spec.vqual;
    (*open, *scan) =
        crate::plan::pb::price_bytes::scan_price_rs(root.cast(), scan_rel.cast(), ix.cast(), 0, vqual.cast())?;
    let hf = if walked >= 0.0 { heap_fetch_cost(rel, walked.min(tuples))? } else { 0.0 };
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
    if !cols_api::plan_table_rs(ptr::from_mut(ap).cast(), relid)? || !rows_compile_impl(ap, k)? {
        return Ok(false);
    }
    let root = ap.root.cast::<c_void>();
    let rel = ap.rel;
    let r0 = nodes::relation(rel.cast());
    let r2 = nodes::relation_target(rel.cast());
    let r3 = nodes::relation_cost(rel.cast());
    let lead = store_lead_att(ap, true)?;
    let cpu_op = snapshot::planner_settings().operator_cost;
    let in_c = CSiftAggCostIn {
        open: SIFT_OPEN_OPS * cpu_op,
        qual_row: f64::from_bits(
            // SAFETY: `root` and `ap.spec.vqual` are live planner pointers.
            unsafe {
                sift_agg_table_qual_cost((root).cast(), (u64::from(relid)) as u32, (ap.spec.vqual).cast_const().cast())
            }
            .map(f64::to_bits)?,
        ),
        tuples: f64::from_bits(r3[1]),
        rows: f64::from_bits(r3[0]),
        pages: r2[3] as f64,
        f_prune: crate::plan::pb::price::clause_prune_rs(root.cast(), crate::pg::node_ptr(r0[3]).cast(), lead as i16)?,
        row_frac: rel_row_frac_impl(ap.relid)?,
        groups: f64::from(k),
        f_join: 0.0,
        ncols_read: spec_ncols_read_rs(&raw const ap.spec)?,
        natts: ((r0[0] >> 32) & 0xFFFF) as i16 as i32,
    };
    *scan = scan_cost(&in_c).total;
    Ok(true)
}
fn make_rows_plan(root: PgPtr, rel: PgPtr, out_rel: PgPtr, relid: u32, ix: PgPtr, from_store: bool) -> CAggPlan {
    let mut p = CAggPlan::zero();
    p.root = root.cast();
    p.rel = rel.cast();
    p.out = out_rel.cast();
    p.relid = relid;
    p.index = ix.cast();
    p.score_ok = true;
    p.batch_ok = true;
    p.rows_from_store = from_store;
    p
}
fn rows_rel_path(root: PgPtr, rel: PgPtr, out_rel: PgPtr, k: u32, from_store: bool) -> Result<PgPtr, SiftError> {
    let parse = read::planner_parse(root.node()).cast::<c_void>();
    let r0 = nodes::relation(rel.cast());
    let relid = nodes::rte(catalog::planner_rte(r0[0] & 0xFFFF, root.node())?)[1] as u32;
    let rows = f64::from_bits(nodes::relation_cost(rel.node())[0]);
    let limit = f64::from(k) - offset_rows(PgPtr::new(parse));
    let topk_lim = snapshot::expression_limits().topk_k as u32;
    let has_win = ((nodes::query(parse.cast())[0] >> 3) & 1) != 0;
    if rows_limit_skip_check(k, SIFT_AGG_ROWS_ALL, topk_lim, limit, rows, has_win) {
        return Ok(PgPtr::default());
    }
    let mut scan = 0.0f64;
    if crate::ile::util::rel_owned_impl(relid, true)? {
        let mut p = make_rows_plan(root, rel, out_rel, relid, PgPtr::default(), from_store);
        return if rows_table_scan(&mut p, relid, k, &mut scan)? {
            rows_path(&mut p, k, rows, scan, rows, PgPtr::default(), 0.0, 0.0)
        } else {
            Ok(PgPtr::default())
        };
    }
    let mut best = PgPtr::default();
    for ix in list_ptrs(read::relopt_indexlist(rel.node()).cast()) {
        if !index_owned_impl(unsafe { PgRef::from_raw(ix.cast()) })? {
            continue;
        }
        let ix_oid = nodes::index(ix.cast())[0] as u32;
        let mut p = make_rows_plan(root, rel, out_rel, ix_oid, PgPtr::new(ix), from_store);
        let irel = catalog::index_open(u64::from(ix_oid))?;
        cols_api::plan_index_rs((&raw mut p).cast(), irel)?;
        let ok = rows_compile_impl(&mut p, k)?;
        let _ = catalog::index_close(irel)?;
        if !ok {
            continue;
        }
        let (mut open, mut walks) = (0.0f64, false);
        let fed = rows_index_price_impl(root, rel, PgPtr::new(ix), &p.spec, &mut open, &mut scan, &mut walks)?;
        let path = rows_path(&mut p, k, rows, scan, fed, PgPtr::default(), 0.0, 0.0)?;
        if best.is_null()
            || f64::from_bits(read::path_total(path.node())) < f64::from_bits(read::path_total(best.node()))
        {
            best = path;
        }
    }
    Ok(best)
}
fn rebind_path_parent(mut p: PgPtr, rel: PgPtr) {
    while !p.is_null() {
        set::path_parent(p.node(), rel.node(), 0);
        let t = tag_of(p.node());
        if t == TAG_SORT_PATH || t == TAG_INCSORT_PATH || t == TAG_PROJ_PATH {
            p = PgPtr::new(crate::pg::node_ptr(nodes::path_children(p.cast())[0]));
        } else {
            break;
        }
    }
}
pub fn add_rows_paths_impl(
    root: *mut sift_abi::PgNode,
    input_rel: *mut sift_abi::PgNode,
    output_rel: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let parse = read::planner_parse(root).cast::<c_void>();
    let f = nodes::query(parse.cast())[0];
    let b = |bit: u32| ((f >> bit) & 1) != 0;
    if b(13) && b(14) && ((b(12) && !b(5)) || b(8)) {
        let msg = b"the query has DISTINCT or a set operation\0";
        crate::plan::pb::refuse::export_arm_refused_by(
            SIFT_AGG_ARM_TOPN.as_ptr().cast_mut().cast(),
            msg.as_ptr().cast_mut().cast(),
            AGG_REFUSE_TOPN_SHAPE,
        )?;
        return Ok(());
    }
    let k = rows_k_of_impl(PgPtr::new(parse))?;
    if k == 0 || b(1) || b(9) || b(10) || b(4) || b(5) || b(8) || b(17) {
        return Ok(());
    }
    let p1 = nodes::planner_relations(root.cast());
    if bms_membership(crate::pg::u64_ptr::<sift_abi::PgBitmapset>(p1[1])) == 2 {
        let join = if b(3) { catalog::join_rel(root, crate::pg::node_ptr(p1[2]))? } else { input_rel };
        if !join.is_null() && ((nodes::relation(join.cast())[0] >> 16) & 0xFF) as u32 == RELOPT_JOINREL {
            let cut = join_cut_rels(u64_pm(root), u64_pm(output_rel))?;
            set::rel_target(output_rel, nodes::upper_target(root, snapshot::planner_constants().ordered));
            let (rr, jr, or, cs) = unsafe {
                (
                    sift_pg_base::pg::borrow::PgRef::from_raw(root.cast()),
                    sift_pg_base::pg::borrow::PgRef::from_raw(join.cast()),
                    sift_pg_base::pg::borrow::PgRef::from_raw(output_rel.cast()),
                    sift_pg_base::pg::borrow::PgSet::from_raw(p_u64(cut)),
                )
            };
            if let (Some(rr), Some(jr), Some(or)) = (rr, jr, or) {
                join_rows_paths(rr, jr, or, k, cs)?;
            }
        }
        return Ok(());
    }
    let rel =
        catalog::base_rel(root, bms_singleton_member(crate::pg::u64_ptr::<sift_abi::PgBitmapset>(p1[1]))? as u64)?
            .cast::<sift_abi::HostRelOptInfo>();
    if unsafe { rel.cast::<sift_pg_sys::pg::RelOptInfo>().as_ref() }.is_some_and(projection_scan_offered) {
        return Ok(());
    }
    if partitioned_rel_ok_impl(unsafe { PgRef::from_raw(root.cast()) }, unsafe { PgRef::from_raw(rel.cast()) })? {
        if b(3) {
            return Ok(());
        }
        set::rel_target(output_rel, nodes::upper_target(root, snapshot::planner_constants().ordered));
        return add_rows_partition_paths_impl(
            unsafe { PgRef::from_raw(root.cast()) },
            unsafe { PgRef::from_raw(rel.cast()) },
            unsafe { PgRef::from_raw(output_rel.cast()) },
            k,
        );
    }
    if !crate::ile::keys_src::base_rel_ok_impl(root.cast(), rel)? {
        return Ok(());
    }
    set::rel_target(output_rel, nodes::upper_target(root, snapshot::planner_constants().ordered));
    let path = rows_rel_path(PgPtr::new(root), PgPtr::new(rel), PgPtr::new(output_rel), k, false)?;
    if !path.is_null() {
        let _ = catalog::add_path(output_rel, path.node())?;
    }
    Ok(())
}
pub unsafe extern "C" fn sift_agg_rows_explain(es: *mut sift_abi::PgExplainState, spec: *const CSiftAggSpec) {
    unsafe {
        run_pg((), || {
            let sp = &*spec;
            let bound = if !sp.topk_count.is_null() {
                let tc = sp.topk_count;
                ({
                    let arg0 = list_first(tc.cast())?.cast();
                    let arg1 = list_nth(tc.cast(), 1)?.cast();
                    pg_try_call(|| sift_agg_topn_bound(arg0, arg1))?
                } as i64 as u64) as i64
            } else if sp.topk == SIFT_AGG_ROWS_ALL {
                -2
            } else {
                i64::from(sp.topk)
            };
            pg_try_call(|| {
                sift_agg_topn_explain(es.cast(), sp.topn_desc.cast(), bound as i64, sp.topk_ties, sp.topk_ties)
            })?;
            let mut aggs = ptr::null_mut::<sift_abi::PgNode>();
            for agg in list_ptrs(sp.agg_desc.cast()) {
                aggs = (lappend(aggs.cast(), (nodes::string_value(agg)[0]) as usize as u64)?).cast();
            }
            if !aggs.is_null() {
                let _ =
                    catalog::explain_list(b"Aggregates\0".as_ptr() as *mut sift_abi::PgNode, aggs.cast(), es.cast())?;
            }
            Ok(())
        });
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_rows_source_scan_price(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    s: *const c_void,
    spec: *const CSiftAggSpec,
    open: *mut f64,
    total: *mut f64,
) {
    unsafe {
        run_pg((), || {
            let scan_rel = crate::plan::host::pg::make_or_copy(26, rel.cast())?;
            if (*spec).rows {
                let ix = crate::pg::node_ptr(nodes::relation_source(s as *mut sift_abi::PgNode)[2]);
                set::rel_target(scan_rel, rows_scan_target(PgPtr::new(rel), PgPtr::new(ix), &*spec)?);
            }
            (*open, *total) = source_price(root, scan_rel, &*s.cast(), 0, false)?;
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_agg_rows_index_price(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    ix: *mut c_void,
    spec: *const CSiftAggSpec,
    open: *mut f64,
    scan: *mut f64,
    walks: *mut bool,
) -> f64 {
    unsafe {
        run_pg(0.0, || {
            let (mut o, mut sc, mut w) = (*open, *scan, false);
            let fed = rows_index_price_impl(
                PgPtr::new(root),
                PgPtr::new(rel),
                PgPtr::new(ix),
                &*spec,
                &mut o,
                &mut sc,
                &mut w,
            )?;
            *open = o;
            *scan = sc;
            guard::write_opt(walks, w);
            Ok(fed)
        })
    }
}
pub unsafe extern "C" fn sift_agg_rows_store_path(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
) -> *mut c_void {
    unsafe {
        run_pg(ptr::null_mut(), || {
            let (ru, relu) = (root, rel);
            let parse = read::planner_parse(ru).cast::<c_void>();
            let f = nodes::query(parse.cast())[0];
            let b = |bit: u32| ((f >> bit) & 1) != 0;
            if !b(13) || b(4) || b(17) {
                return Ok(ptr::null_mut());
            }
            let kind = ((nodes::relation(relu.cast())[0] >> 16) & 0xFF) as u32;
            if kind == RELOPT_JOINREL {
                if b(3) {
                    return Ok(ptr::null_mut());
                }
                let tmp = crate::plan::host::pg::make_or_copy(26, relu.cast())?;
                set::paths(tmp, ptr::null_mut(), 1);
                let cut = join_cut_rels(u64_pm(ru), u64_pm(relu))?;
                if let (Some(rr), Some(jr), Some(or)) = (
                    sift_pg_base::pg::borrow::PgRef::from_raw(ru.cast()),
                    sift_pg_base::pg::borrow::PgRef::from_raw(relu.cast()),
                    sift_pg_base::pg::borrow::PgRef::from_raw(tmp.cast()),
                ) {
                    join_rows_paths(
                        rr,
                        jr,
                        or,
                        SIFT_AGG_ROWS_ALL,
                        sift_pg_base::pg::borrow::PgSet::from_raw(p_u64(cut)),
                    )?;
                }
                let mut best = ptr::null_mut::<sift_abi::PgNode>();
                for p in list_ptrs(read::relopt_pathlist(tmp).cast()) {
                    if best.is_null() || f64::from_bits(read::path_total(p)) < f64::from_bits(read::path_total(best)) {
                        best = p;
                    }
                }
                if !best.is_null() {
                    rebind_path_parent(PgPtr::new(best), PgPtr::new(relu));
                }
                return Ok(best.cast());
            }
            if kind != RELOPT_BASEREL || !crate::ile::keys_src::base_rel_ok_impl(ru, relu.cast())? {
                return Ok(ptr::null_mut());
            }
            rows_rel_path(PgPtr::new(ru), PgPtr::new(relu), PgPtr::new(relu), SIFT_AGG_ROWS_ALL, true).map(|p| p.cast())
        })
    }
}
