#![cfg(feature = "host-pg")]
pub use super::topn_cost::{RowsAddImplArgs, rows_add_impl};
use super::topn_cost::{RowsPathArgs, heap_fetch_cost, offset_rows, rows_path, rows_scan_target};
use crate::hooks::sift_agg_proj_sort_offered;
use crate::hooks::{
    sift_agg_join_cut_rels, sift_agg_spec_ext, sift_agg_topn_bound, sift_agg_topn_explain,
    sift_is_score_expr, sift_store_order_ops,
};
use crate::ile::jsonb::sift_agg_strip_safe_json_casts;
use crate::ile::keys_src::{sift_agg_source_scan_price, sift_agg_table_qual_cost};
use crate::ile::safety::agg_planned_qual_may_raise;
use crate::ile::safety_pred::agg_planned_expr_may_raise;
use crate::ile::util::sift_agg_rel_row_frac;
use crate::plan::abi::rewrite::{
    AGG_REFUSE_JSON_ORDER, AGG_REFUSE_JSONB, AGG_REFUSE_NONE, AGG_REFUSE_TOPN_SHAPE, CAggPlan,
    CSiftAggCostIn, RELOPT_BASEREL, RELOPT_JOINREL, REWRITE_TAG_CONST as TAG_CONST,
    REWRITE_TAG_CUSTOM_PATH as TAG_CUSTOM_PATH,
    REWRITE_TAG_GATHER_MERGE_PATH as TAG_GATHER_MERGE_PATH,
    REWRITE_TAG_INCSORT_PATH as TAG_INCSORT_PATH, REWRITE_TAG_PROJ_PATH as TAG_PROJ_PATH,
    REWRITE_TAG_SORT_PATH as TAG_SORT_PATH, REWRITE_TAG_VAR as TAG_VAR, SAGG_SRC_DIM,
    SIFT_AGG_ARM_TOPN, SIFT_AGG_ROWS_ALL, SIFT_AGG_SCORE_ATTNO, SIFT_OPEN_PART_OPS,
    SIFT_ROWS_MORSELS, agg_refused_at, zero_spec,
};
use crate::plan::bridge::pg::{
    bms_membership, bms_singleton_member, expr_type_mod_coll, lappend, list_copy_head, list_len,
    list_nth, list_to_vec, palloc, run_pg, tag_of,
};
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::SIFT_OPEN_OPS;
use crate::plan::cte::cols_api;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::read;
use crate::plan::host::fields::{FD_SIFTORDEROPS_LEAD_ATT, FD_SIFTORDEROPS_WALK_ROWS};
use crate::plan::host::invoke;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing;
use crate::plan::host::snapshot;
use crate::plan::join::plan::lookup::sift_agg_join_rows_paths;
use crate::plan::order::jsonb::sift_agg_json_cast_order_ok;
use crate::plan::pb::cost_scan::sift_agg_scan_cost;
use crate::plan::pb::exports::card::{
    sift_agg_clause_prune, sift_agg_scan_price, sift_agg_spec_ncols_read,
};
use crate::plan::pb::exports::sift_agg_arm_refused_by;
use crate::plan::qual::exports::{sift_agg_json_type_clash, sift_agg_values_exact};
use crate::plan::qual::filter::{compile_quals_impl, index_complete_impl};
use crate::plan::rewrites::partition::{add_rows_partition_paths_impl, partitioned_rel_ok_impl};
use crate::plan::rewrites::plan::index_owned_impl;
use crate::plan::rewrites::plan_compile::{compile_sort_key_impl, plan_rel_impl};
use crate::plan::star::plan::sift_agg_star_rows_paths;
use crate::plan::tail::rows_out::rows_outputs_impl;
use crate::plan::tail::topk_hooks::{rows_count_of_impl, rows_k_of_impl};
use crate::plan::unnest::exists::plan::sift_agg_unnest_exists_seed;
use crate::plan::unnest::plan::sift_agg_unnest_ready;
use core::ffi::c_void;
use core::mem;
use core::ptr;
use sift_cost::plan_cost::{
    RowsIndexWalkCostArgs, rows_index_walk_cost, rows_limit_skip_check, rows_served_asks,
};
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::exec_group_topk::CSiftAggTopKItem;
use sift_pg_base::guard;
fn rows_keys(p: *mut CAggPlan) -> Result<bool, SiftError> {
    unsafe {
        let ap = &mut *p;
        let parse = nodes::planner(ap.root.cast())[0] as usize as *mut sift_abi::PgNode;
        let q0 = nodes::query(parse);
        let sc = read::query_sort_clause(parse).cast::<c_void>();
        let max_items = snapshot::expression_limits().topk_items as i32;
        if list_len(sc.cast()) > max_items {
            return Ok(false);
        }
        ap.spec.key = palloc(SIFT_AGG_MAX_KEYS * mem::size_of::<CSiftAggCol>())?.cast();
        let has_win = ((q0[0] >> 3) & 1) != 0;
        for sgc in list_to_vec(sc.cast())? {
            let e = throwing::sort_expression(sgc, q0[3] as usize as *mut sift_abi::PgNode)?;
            let k_ptr = ap.spec.key.add(ap.spec.nkeys as usize);
            if tag_of(e) == TAG_CONST
                || !compile_sort_key_impl(p, e, k_ptr)?
                || (ap.spec.ntopk == 0 && !has_win && (*k_ptr).attno == SIFT_AGG_SCORE_ATTNO)
            {
                ap.spec.topk_ties = ap.spec.ntopk > 0;
                return Ok(ap.spec.topk_ties);
            }
            let sg = nodes::sort_group(sgc);
            let idx = ap.spec.ntopk as usize;
            ap.spec.topk_item[idx] = CSiftAggTopKItem {
                pos: ap.spec.nkeys,
                sortop: sg[2] as u32,
                collid: expr_type_mod_coll(e)?.2,
                nulls_first: (sg[3] & 1) != 0,
            };
            ap.spec.nkeys += 1;
            ap.spec.ntopk += 1;
        }
        ap.spec.topk_ties = ((q0[0] >> 19) & 1) != 0;
        Ok(true)
    }
}
pub fn sort_exprs_cost(root: *mut sift_abi::PgNode, rows: f64) -> Result<f64, SiftError> {
    let parse = read::planner_parse(root).cast::<c_void>();
    let tl = read::query_target_list(parse).cast::<c_void>();
    let mut cost = 0.0f64;
    for sgc in list_to_vec(read::query_sort_clause(parse))? {
        let e = throwing::sort_expression(sgc, tl.cast())?;
        if tag_of(e) == TAG_VAR {
            continue;
        }
        let qc = catalog::qual_cost(e, root)?;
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
fn rows_served(p: *const CAggPlan) -> Result<bool, SiftError> {
    unsafe {
        let ap = &*p;
        let asks = rows_served_asks(
            ap.spec.naggs,
            ap.spec.nderive,
            !ap.spec.ext.is_null(),
            ap.spec.text_indexoid != 0,
        );
        if !ap.spec.ext.is_null() {
            let x = &*ap.spec.ext;
            if x.unnest && (!x.row_tests || !rows_tests_ok(ap) || ap.spec.text_indexoid != 0) {
                return Ok(false);
            }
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
        let rel = plan_rel_impl(p)?;
        Ok(invoke::bool_ptr(
            sift_agg_values_exact as *mut sift_abi::PgNode,
            (&raw const rel).cast_mut().cast(),
        )? != 0)
    }
}
fn rows_quals(p: *mut CAggPlan) -> Result<bool, SiftError> {
    let ap = unsafe { &mut *p };
    let seeded = ap.xseed.is_null()
        && rows_tests_ok(ap)
        && invoke::bool_ptr_ptr(
            sift_agg_unnest_exists_seed as *mut sift_abi::PgNode,
            p.cast(),
            ptr::null_mut(),
        )? != 0;
    if seeded {
        ap.spec.ext = ap.xseed;
    }
    let mut ok = compile_quals_impl(p)?;
    if ok && seeded {
        ok = invoke::bool_ptr(sift_agg_unnest_ready as *mut sift_abi::PgNode, p.cast())? != 0;
    }
    if !ok {
        cols_api::single_refused_rs(p.cast())?;
    }
    Ok(ok)
}
fn sorts_all(mut path: *mut sift_abi::PgNode) -> bool {
    loop {
        let t = tag_of(path);
        if t == TAG_PROJ_PATH || t == TAG_GATHER_MERGE_PATH {
            path = nodes::path_children(path.cast())[0] as usize as *mut sift_abi::PgNode;
        } else {
            return t == TAG_SORT_PATH;
        }
    }
}
fn rows_quiet(p: *mut CAggPlan) -> Result<bool, SiftError> {
    let _ext = PtRestHost::bind(|_, a, b, c, d, _, _| {
        let mut out = [0u64; 4];
        let ap = unsafe { &*p };
        match d {
            7 if c == 1 => {
                let mut is_max = false;
                let ok = invoke::bool_ptr_u32_ptr(
                    sift_is_score_expr as *mut sift_abi::PgNode,
                    a as usize as *mut sift_abi::PgNode,
                    b,
                    (&raw mut is_max).cast(),
                )? != 0;
                out[0] = u64::from(ok && !is_max);
            }
            10 => {
                out[0] = (invoke::ptr_ptr_ptr(
                    sift_agg_strip_safe_json_casts as *mut sift_abi::PgNode,
                    p.cast(),
                    a as usize as *mut sift_abi::PgNode,
                )?) as usize as u64
            }
            11 => {
                let f = if b == 1 {
                    agg_planned_qual_may_raise as *mut sift_abi::PgNode
                } else {
                    agg_planned_expr_may_raise as *mut sift_abi::PgNode
                };
                out[0] =
                    invoke::bool_ptr_ptr(f, ap.root.cast(), a as usize as *mut sift_abi::PgNode)?;
            }
            12 => {
                let qc = catalog::qual_cost(a as usize as *mut sift_abi::PgNode, ap.root.cast())?;
                let cpu_op = snapshot::planner_settings().operator_cost;
                out[0] = u64::from(f64::from_bits(qc.1) > 10.0 * cpu_op);
            }
            13 => {
                let mut in_order = false;
                for path in list_to_vec(read::relopt_pathlist(ap.out))? {
                    if tag_of(path as usize as *mut sift_abi::PgNode) != TAG_CUSTOM_PATH
                        && catalog::disabled(path as usize as *mut sift_abi::PgNode)? == 0
                        && !sorts_all(path as usize as *mut sift_abi::PgNode)
                    {
                        in_order = true;
                    }
                }
                out[0] = u64::from(in_order);
            }
            14 => {
                let q = nodes::planner(ap.root.cast())[0] as usize as *mut sift_abi::PgNode;
                let lead = unsafe { *ap.spec.key.add(ap.spec.topk_item[0].pos as usize) };
                let sorted = list_copy_head(read::query_sort_clause(q).cast(), ap.spec.ntopk)?;
                let r0 = nodes::relation(ap.rel.cast());
                let jrow = !ap.spec.ext.is_null() && unsafe { (*ap.spec.ext).jexpr_row };
                out[0] = (q) as usize as u64;
                out[1] = r0[3];
                out[2] = (r0[0] & 0xFFFF)
                    | (u64::from(!ap.text.is_null() && list_len(ap.text_queries.cast()) == 1)
                        << 32)
                    | (u64::from(lead.derive == 0 && lead.src != SAGG_SRC_DIM) << 33)
                    | (u64::from(jrow) << 34)
                    | ((ap.spec.ntopk as u64) << 40);
                out[3] = (throwing::sort_expressions(sorted, read::query_target_list(q).cast())?)
                    as usize as u64;
            }
            _ => {}
        }
        Ok(out)
    });
    let host = PtRestHost::new(&_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(30, &host, &[], &mut out)?;
    let ap = unsafe { &mut *p };
    ap.spec.rows_unbounded = out[1] != 0;
    Ok(out[0] != 0 || agg_refused_at(ap, AGG_REFUSE_TOPN_SHAPE, ptr::null_mut()))
}
pub fn rows_compile_impl(p: *mut CAggPlan, k: u32) -> Result<bool, SiftError> {
    let ap = unsafe { &mut *p };
    let parse = nodes::planner(ap.root.cast())[0] as usize as *mut sift_abi::PgNode;
    let ext = invoke::ptr_ptr(sift_agg_spec_ext as *mut sift_abi::PgNode, p.cast())?;
    let jmem = ap.spec.jmembers;
    ap.spec = zero_spec();
    ap.spec.relid = ap.relid;
    ap.spec.is_table = ap.is_table;
    ap.spec.rows = true;
    ap.spec.topk = k;
    ap.spec.topk_count = rows_count_of_impl(parse)?.cast();
    ap.spec.ext = ext.cast();
    ap.spec.jmembers = jmem;
    ap.freg = u2p(invoke::new_registry()?);
    ap.cap_aggs = 0;
    ap.cap_funcs = 0;
    ap.why = AGG_REFUSE_NONE;
    ap.why_at = ptr::null_mut();
    Ok(!ap.ops.is_null()
        && index_complete_impl(p)?
        && rows_keys(p)?
        && rows_outputs_impl(p)?
        && rows_quals(p)?
        && rows_quiet(p)?
        && rows_served(p)?
        && (invoke::bool_ptr(
            sift_agg_json_type_clash as *mut sift_abi::PgNode,
            (&raw const ap.spec).cast_mut().cast(),
        )? == 0
            || agg_refused_at(ap, AGG_REFUSE_JSONB, ptr::null_mut()))
        && (invoke::bool_ptr(
            sift_agg_json_cast_order_ok as *mut sift_abi::PgNode,
            p.cast(),
        )? != 0
            || agg_refused_at(ap, AGG_REFUSE_JSON_ORDER, ptr::null_mut())))
}
pub fn rows_index_price_impl(
    root: *mut sift_abi::PgNode,
    rel: *mut sift_abi::PgNode,
    ix: *mut sift_abi::HostIndexOptInfo,
    spec: *const CSiftAggSpec,
    open: &mut f64,
    scan: &mut f64,
    walks: &mut bool,
) -> Result<f64, SiftError> {
    let ix_oid = nodes::index(ix.cast_const())[0] as u32;
    let ord = invoke::ptr_u32_bool(
        sift_store_order_ops as *mut sift_abi::PgNode,
        u64::from(ix_oid),
        0,
    )?;
    let walk_fn: *mut sift_abi::PgNode = if !ord.is_null() {
        field_pointer(ord, FD_SIFTORDEROPS_WALK_ROWS)
    } else {
        ptr::null_mut()
    };
    let can_walk = !walk_fn.is_null();
    let r3 = nodes::relation_cost(rel);
    let (rows, tuples) = (f64::from_bits(r3[0]), f64::from_bits(r3[1]));
    let walked = if can_walk {
        let sel = (rows / tuples.max(1.0)).max(1e-9);
        f64::from_bits(invoke::f64_ptr_f64(
            walk_fn,
            spec.cast_mut().cast(),
            sel.to_bits(),
        )?)
    } else {
        -1.0
    };
    let scan_rel = crate::plan::host::pg::make_or_copy(26, rel)?;
    set::rel_target(scan_rel, rows_scan_target(rel, ix.cast(), spec)?);
    let vqual = unsafe { (*spec).vqual };
    let _ = invoke::void_ptr_ptr_ptr_i16_ptr_ptr_ptr(
        sift_agg_scan_price as *mut sift_abi::PgNode,
        root,
        scan_rel,
        ix.cast(),
        0,
        vqual.cast(),
        ptr::from_mut(open).cast(),
        ptr::from_mut(scan).cast(),
    )?;
    let hf = if walked >= 0.0 {
        heap_fetch_cost(rel, walked.min(tuples))?
    } else {
        0.0
    };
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
fn rows_table_scan(
    p: *mut CAggPlan,
    relid: u32,
    k: u32,
    scan: &mut f64,
) -> Result<bool, SiftError> {
    if !cols_api::plan_table_rs(p.cast(), relid)? || !rows_compile_impl(p, k)? {
        return Ok(false);
    }
    let ap = unsafe { &*p };
    let root = ap.root.cast::<c_void>();
    let rel = ap.rel;
    let r0 = nodes::relation(rel.cast());
    let r2 = nodes::relation_target(rel.cast());
    let r3 = nodes::relation_cost(rel.cast());
    let lead = if !ap.ops.is_null() {
        let ord = nodes::store_ops(ap.ops.cast())[1] as usize as *mut sift_abi::PgNode;
        if !ord.is_null() {
            let lf = field_pointer(ord, FD_SIFTORDEROPS_LEAD_ATT);
            invoke::int_u32_bool(lf, u64::from(ap.relid), 1)? as i64 as i16
        } else {
            0
        }
    } else {
        0
    };
    let cpu_op = snapshot::planner_settings().operator_cost;
    let in_c = CSiftAggCostIn {
        open: SIFT_OPEN_OPS * cpu_op,
        qual_row: f64::from_bits(invoke::f64_ptr_u32_ptr(
            sift_agg_table_qual_cost as *mut sift_abi::PgNode,
            root.cast(),
            u64::from(relid),
            ap.spec.vqual.cast(),
        )?),
        tuples: f64::from_bits(r3[1]),
        rows: f64::from_bits(r3[0]),
        pages: r2[3] as f64,
        f_prune: f64::from_bits(invoke::f64_ptr_ptr_i16(
            sift_agg_clause_prune as *mut sift_abi::PgNode,
            root.cast(),
            r0[3] as usize as *mut sift_abi::PgNode,
            i64::from(lead) as u64,
        )?),
        row_frac: f64::from_bits(invoke::f64_u32(
            sift_agg_rel_row_frac as *mut sift_abi::PgNode,
            u64::from(ap.relid),
        )?),
        groups: f64::from(k),
        f_join: 0.0,
        ncols_read: invoke::int_ptr(
            sift_agg_spec_ncols_read as *mut sift_abi::PgNode,
            (&raw const ap.spec).cast_mut().cast(),
        )? as i64 as i32,
        natts: ((r0[0] >> 32) & 0xFFFF) as i16 as i32,
    };
    let mut open = 0.0f64;
    let _ = invoke::void_ptr_ptr_ptr(
        sift_agg_scan_cost as *mut sift_abi::PgNode,
        (&raw const in_c).cast_mut().cast(),
        (&raw mut open).cast(),
        ptr::from_mut(scan).cast(),
    )?;
    Ok(true)
}
fn rows_rel_path(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::PgNode,
    out_rel: *mut sift_abi::PgNode,
    k: u32,
    from_store: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let parse = read::planner_parse(root).cast::<c_void>();
    let r0 = nodes::relation(rel.cast());
    let relid = nodes::rte(catalog::planner_rte(r0[0] & 0xFFFF, root.cast())?)[1] as u32;
    let rows = f64::from_bits(nodes::relation_cost(rel)[0]);
    let limit = f64::from(k) - offset_rows(parse.cast());
    let topk_lim = snapshot::expression_limits().topk_k as u32;
    let has_win = ((nodes::query(parse.cast())[0] >> 3) & 1) != 0;
    if rows_limit_skip_check(k, SIFT_AGG_ROWS_ALL, topk_lim, limit, rows, has_win) {
        return Ok(ptr::null_mut());
    }
    let mut scan = 0.0f64;
    if crate::ile::util::rel_owned_impl(relid, true)? {
        let mut p = CAggPlan::zero();
        p.root = root;
        p.rel = rel.cast();
        p.out = out_rel.cast();
        p.relid = relid;
        p.score_ok = true;
        p.batch_ok = true;
        p.rows_from_store = from_store;
        return if rows_table_scan(&raw mut p, relid, k, &mut scan)? {
            rows_path(RowsPathArgs {
                p: &raw mut p,
                k,
                offered: rows,
                scan,
                fed: rows,
                dims: ptr::null_mut(),
                dims_startup: 0.0,
                dims_total: 0.0,
            })
        } else {
            Ok(ptr::null_mut())
        };
    }
    let mut best = ptr::null_mut::<sift_abi::PgNode>();
    for ix in list_to_vec(read::relopt_indexlist(rel))? {
        if !index_owned_impl(ix as usize as *mut sift_abi::HostIndexOptInfo)? {
            continue;
        }
        let ix_oid = nodes::index(ix as *const _)[0] as u32;
        let mut p = CAggPlan::zero();
        p.root = root;
        p.rel = rel.cast();
        p.out = out_rel.cast();
        p.relid = ix_oid;
        p.index = u2p(ix);
        p.score_ok = true;
        p.batch_ok = true;
        p.rows_from_store = from_store;
        let irel = catalog::index_open(u64::from(ix_oid))?;
        cols_api::plan_index_rs((&raw mut p).cast(), irel)?;
        let ok = rows_compile_impl(&raw mut p, k)?;
        let _ = catalog::index_close(irel)?;
        if !ok {
            continue;
        }
        let (mut open, mut walks) = (0.0f64, false);
        let fed = rows_index_price_impl(
            root.cast(),
            rel,
            ix as usize as *mut sift_abi::HostIndexOptInfo,
            &raw const p.spec,
            &mut open,
            &mut scan,
            &mut walks,
        )?;
        let path = rows_path(RowsPathArgs {
            p: &raw mut p,
            k,
            offered: rows,
            scan,
            fed,
            dims: ptr::null_mut(),
            dims_startup: 0.0,
            dims_total: 0.0,
        })?;
        if best.is_null()
            || f64::from_bits(read::path_total(path)) < f64::from_bits(read::path_total(best))
        {
            best = path.cast();
        }
    }
    Ok(best.cast())
}
fn rebind_path_parent(mut p: *mut sift_abi::PgNode, rel: *mut sift_abi::PgNode) {
    while !p.is_null() {
        set::path_parent(p, rel, 0);
        let t = tag_of(p);
        if t == TAG_SORT_PATH || t == TAG_INCSORT_PATH || t == TAG_PROJ_PATH {
            p = nodes::path_children(p.cast())[0] as usize as *mut sift_abi::PgNode;
        } else {
            break;
        }
    }
}
fn add_star_join_rows_paths(
    root: *mut sift_abi::PgNode,
    join: *mut sift_abi::PgNode,
    dst: *mut sift_abi::PgNode,
    k: u32,
    cut: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let _ = invoke::void_ptr_ptr_ptr_u32_ptr(
        sift_agg_star_rows_paths as *mut sift_abi::PgNode,
        root,
        join,
        dst,
        u64::from(k),
        cut,
    )?;
    let _ = invoke::void_ptr_ptr_ptr_u32_ptr(
        sift_agg_join_rows_paths as *mut sift_abi::PgNode,
        root,
        join,
        dst,
        u64::from(k),
        cut,
    )?;
    Ok(())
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
        let _ = invoke::void_ptr_u32_ptr(
            sift_agg_arm_refused_by as *mut sift_abi::PgNode,
            SIFT_AGG_ARM_TOPN.as_ptr().cast_mut().cast(),
            u64::from(AGG_REFUSE_TOPN_SHAPE),
            msg.as_ptr().cast_mut().cast(),
        )?;
        return Ok(());
    }
    let k = rows_k_of_impl(parse.cast())?;
    if k == 0 || b(1) || b(9) || b(10) || b(4) || b(5) || b(8) || b(17) {
        return Ok(());
    }
    let p1 = nodes::planner_relations(root.cast());
    if bms_membership(p1[1] as usize as *mut sift_abi::PgBitmapset) == 2 {
        let join = if b(3) {
            catalog::join_rel(root, p1[2] as usize as *mut sift_abi::PgNode)?
        } else {
            input_rel
        };
        if !join.is_null()
            && ((nodes::relation(join.cast())[0] >> 16) & 0xFF) as u32 == RELOPT_JOINREL
        {
            let cut = invoke::ptr_ptr_ptr(
                sift_agg_join_cut_rels as *mut sift_abi::PgNode,
                root,
                output_rel,
            )?;
            set::rel_target(
                output_rel,
                nodes::upper_target(root, snapshot::planner_constants().ordered),
            );
            add_star_join_rows_paths(root, join, output_rel, k, cut)?;
        }
        return Ok(());
    }
    let rel = catalog::base_rel(
        root,
        bms_singleton_member(p1[1] as usize as *mut sift_abi::PgBitmapset)? as u64,
    )?
    .cast::<sift_abi::HostRelOptInfo>();
    if unsafe { sift_agg_proj_sort_offered(rel.cast::<c_void>().cast_const().cast()) } {
        return Ok(());
    }
    if partitioned_rel_ok_impl(root, rel.cast())? {
        if b(3) {
            return Ok(());
        }
        set::rel_target(
            output_rel,
            nodes::upper_target(root, snapshot::planner_constants().ordered),
        );
        return add_rows_partition_paths_impl(root, rel.cast(), output_rel, k);
    }
    if !crate::ile::keys_src::base_rel_ok_impl(root.cast(), rel)? {
        return Ok(());
    }
    set::rel_target(
        output_rel,
        nodes::upper_target(root, snapshot::planner_constants().ordered),
    );
    let path = rows_rel_path(root.cast(), rel.cast(), output_rel, k, false)?;
    if !path.is_null() {
        let _ = catalog::add_path(output_rel, path)?;
    }
    Ok(())
}
pub unsafe extern "C" fn sift_agg_rows_explain(
    es: *mut sift_abi::PgExplainState,
    spec: *const CSiftAggSpec,
) {
    unsafe {
        run_pg((), || {
            let sp = &*spec;
            let bound = if !sp.topk_count.is_null() {
                let tc = sp.topk_count;
                invoke::i64_ptr_ptr(
                    sift_agg_topn_bound as *mut sift_abi::PgNode,
                    list_nth(tc.cast(), 0)?.cast(),
                    list_nth(tc.cast(), 1)?.cast(),
                )? as i64
            } else if sp.topk == SIFT_AGG_ROWS_ALL {
                -2
            } else {
                i64::from(sp.topk)
            };
            let _ = invoke::void_ptr_ptr_i64_bool_bool(
                sift_agg_topn_explain as *mut sift_abi::PgNode,
                es.cast(),
                sp.topn_desc.cast(),
                bound as u64,
                u64::from(sp.topk_ties),
                u64::from(sp.topk_ties),
            )?;
            let mut aggs = ptr::null_mut::<sift_abi::PgNode>();
            for agg in list_to_vec(sp.agg_desc.cast())? {
                aggs = (lappend(
                    aggs.cast(),
                    (nodes::string_value(agg as usize as *mut sift_abi::PgNode)[0]) as usize as u64,
                )?)
                .cast();
            }
            if !aggs.is_null() {
                let _ = catalog::explain_list(
                    b"Aggregates\0".as_ptr().cast_mut().cast(),
                    aggs.cast(),
                    es.cast(),
                )?;
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_agg_rows_compile(p: *mut CAggPlan, k: u32) -> bool {
    unsafe { run_pg(false, || rows_compile_impl(p, k)) }
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_rows_add(
    p: *mut CAggPlan,
    k: u32,
    offered: f64,
    fed: f64,
    scan: f64,
    dims: *mut c_void,
    dims_startup: f64,
    dims_total: f64,
) {
    unsafe {
        run_pg((), || {
            rows_add_impl(RowsAddImplArgs {
                p,
                k,
                offered,
                fed,
                scan,
                dims: dims.cast(),
                dims_startup,
                dims_total,
            })
        });
    }
}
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
                let ix = nodes::relation_source(s.cast_mut().cast())[2] as usize
                    as *mut sift_abi::PgNode;
                set::rel_target(scan_rel, rows_scan_target(rel.cast(), ix, spec)?);
            }
            let _ = invoke::void_ptr_ptr_ptr_i16_ptr_ptr(
                sift_agg_source_scan_price as *mut sift_abi::PgNode,
                root.cast(),
                scan_rel,
                s.cast_mut().cast(),
                0,
                open.cast(),
                total.cast(),
            )?;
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
                root.cast(),
                rel.cast(),
                ix.cast(),
                spec,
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
                let cut = invoke::ptr_ptr_ptr(
                    sift_agg_join_cut_rels as *mut sift_abi::PgNode,
                    ru.cast(),
                    relu.cast(),
                )?;
                add_star_join_rows_paths(ru.cast(), relu.cast(), tmp, SIFT_AGG_ROWS_ALL, cut)?;
                let mut best = ptr::null_mut::<sift_abi::PgNode>();
                for p in list_to_vec(read::relopt_pathlist(tmp))? {
                    if best.is_null()
                        || f64::from_bits(read::path_total(p as usize as *mut sift_abi::PgNode))
                            < f64::from_bits(read::path_total(best))
                    {
                        best = (p as usize as *mut sift_abi::PgNode).cast();
                    }
                }
                if !best.is_null() {
                    rebind_path_parent(best.cast(), relu.cast());
                }
                return Ok(best.cast());
            }
            if kind != RELOPT_BASEREL || !crate::ile::keys_src::base_rel_ok_impl(ru, relu.cast())? {
                return Ok(ptr::null_mut());
            }
            (rows_rel_path(ru, relu.cast(), relu.cast(), SIFT_AGG_ROWS_ALL, true)).map(|p| p.cast())
        })
    }
}
