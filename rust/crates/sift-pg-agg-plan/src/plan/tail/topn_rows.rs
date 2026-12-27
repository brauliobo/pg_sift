#![cfg(feature = "host-pg")]
pub use super::topn_cost::rows_add_impl;
use super::topn_cost::{heap_fetch_cost, offset_rows, rows_path, rows_scan_target};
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
use crate::plan::bridge::rewrite::{p2u, u2p};
use crate::plan::consts::SIFT_OPEN_OPS;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::read;
use crate::plan::host::fields::{FD_SIFTORDEROPS_LEAD_ATT, FD_SIFTORDEROPS_WALK_ROWS};
use crate::plan::host::invoke;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing::pg_try;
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
use core::ptr;
use sift_cost::plan_cost::{rows_index_walk_cost, rows_limit_skip_check, rows_served_asks};
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::exec_group_topk::CSiftAggTopKItem;
fn rows_keys(p: *mut CAggPlan) -> Result<bool, SiftError> {
    unsafe {
        let ap = &mut *p;
        let parse = nodes::planner(ap.root.cast())[0];
        let q0 = nodes::query(parse);
        let sc = read::query_sort_clause(parse);
        let max_items = snapshot::expression_limits().topk_items as i32;
        if list_len(sc) > max_items {
            return Ok(false);
        }
        ap.spec.key = u2p(palloc(
            SIFT_AGG_MAX_KEYS * core::mem::size_of::<CSiftAggCol>(),
        )?);
        let has_win = ((q0[0] >> 3) & 1) != 0;
        for sgc in list_to_vec(sc)? {
            let e = pg_try(57, &[sgc, q0[3], 0, 0])?[0];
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
pub fn sort_exprs_cost(root: u64, rows: f64) -> Result<f64, SiftError> {
    let parse = read::planner_parse(root);
    let tl = read::query_target_list(parse);
    let mut cost = 0.0f64;
    for sgc in list_to_vec(read::query_sort_clause(parse))? {
        let e = pg_try(57, &[sgc, tl, 0, 0])?[0];
        if tag_of(e) == TAG_VAR {
            continue;
        }
        let qc = pg_try(112, &[e, root])?;
        cost += f64::from_bits(qc[0]) + f64::from_bits(qc[1]) * rows;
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
        Ok(invoke::call!(sift_agg_values_exact, bool_ptr, p2u(&raw const rel))? != 0)
    }
}
fn rows_quals(p: *mut CAggPlan) -> Result<bool, SiftError> {
    let ap = unsafe { &mut *p };
    let seeded = ap.xseed.is_null()
        && rows_tests_ok(ap)
        && invoke::call!(sift_agg_unnest_exists_seed, bool_ptr_ptr, p2u(p), 0)? != 0;
    if seeded {
        ap.spec.ext = ap.xseed;
    }
    let mut ok = compile_quals_impl(p)?;
    if ok && seeded {
        ok = invoke::call!(sift_agg_unnest_ready, bool_ptr, p2u(p))? != 0;
    }
    if !ok {
        crate::plan::cte::cols_api::single_refused_rs(p2u(p))?;
    }
    Ok(ok)
}
fn sorts_all(mut path: u64) -> bool {
    loop {
        let t = tag_of(path);
        if t == TAG_PROJ_PATH || t == TAG_GATHER_MERGE_PATH {
            path = nodes::path_children(path as *const _)[0];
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
                let ok = invoke::call!(
                    sift_is_score_expr,
                    bool_ptr_u32_ptr,
                    a,
                    b,
                    p2u(&raw mut is_max)
                )? != 0;
                out[0] = u64::from(ok && !is_max);
            }
            10 => out[0] = invoke::call!(sift_agg_strip_safe_json_casts, ptr_ptr_ptr, p2u(p), a)?,
            11 => {
                let f = if b == 1 {
                    agg_planned_qual_may_raise as *mut c_void
                } else {
                    agg_planned_expr_may_raise as *mut c_void
                };
                out[0] = invoke::bool_ptr_ptr(f, p2u(ap.root), a)?;
            }
            12 => {
                let qc = pg_try(112, &[a, p2u(ap.root)])?;
                let cpu_op = snapshot::planner_settings().operator_cost;
                out[0] = u64::from(f64::from_bits(qc[1]) > 10.0 * cpu_op);
            }
            13 => {
                let mut in_order = false;
                for path in list_to_vec(read::relopt_pathlist(p2u(ap.out)))? {
                    if tag_of(path) != TAG_CUSTOM_PATH
                        && pg_try(126, &[path, 0, 0, 1])?[0] == 0
                        && !sorts_all(path)
                    {
                        in_order = true;
                    }
                }
                out[0] = u64::from(in_order);
            }
            14 => {
                let q = nodes::planner(ap.root.cast())[0];
                let lead = unsafe { *ap.spec.key.add(ap.spec.topk_item[0].pos as usize) };
                let sorted = list_copy_head(read::query_sort_clause(q), ap.spec.ntopk)?;
                let r0 = nodes::relation(ap.rel.cast());
                let jrow = !ap.spec.ext.is_null() && unsafe { (*ap.spec.ext).jexpr_row };
                out[0] = q;
                out[1] = r0[3];
                out[2] = (r0[0] & 0xFFFF)
                    | (u64::from(!ap.text.is_null() && list_len(p2u(ap.text_queries)) == 1) << 32)
                    | (u64::from(lead.derive == 0 && lead.src != SAGG_SRC_DIM) << 33)
                    | (u64::from(jrow) << 34)
                    | ((ap.spec.ntopk as u64) << 40);
                out[3] = pg_try(57, &[sorted, read::query_target_list(q), 0, 1])?[0];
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
    let parse = nodes::planner(ap.root.cast())[0];
    let ext = invoke::call!(sift_agg_spec_ext, ptr_ptr, p2u(p))?;
    let jmem = ap.spec.jmembers;
    ap.spec = zero_spec();
    ap.spec.relid = ap.relid;
    ap.spec.is_table = ap.is_table;
    ap.spec.rows = true;
    ap.spec.topk = k;
    ap.spec.topk_count = u2p(rows_count_of_impl(parse)?);
    ap.spec.ext = u2p(ext);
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
        && (invoke::call!(sift_agg_json_type_clash, bool_ptr, p2u(&raw const ap.spec))? == 0
            || agg_refused_at(ap, AGG_REFUSE_JSONB, ptr::null_mut()))
        && (invoke::call!(sift_agg_json_cast_order_ok, bool_ptr, p2u(p))? != 0
            || agg_refused_at(ap, AGG_REFUSE_JSON_ORDER, ptr::null_mut())))
}
pub fn rows_index_price_impl(
    root: u64,
    rel: u64,
    ix: u64,
    spec: *const CSiftAggSpec,
    open: &mut f64,
    scan: &mut f64,
    walks: &mut bool,
) -> Result<f64, SiftError> {
    let ix_oid = nodes::index(ix as *const _)[0] as u32;
    let ord = invoke::call!(sift_store_order_ops, ptr_u32_bool, u64::from(ix_oid), 0)?;
    let walk_fn: *mut c_void = if ord != 0 {
        u2p(fd_get(u2p(ord), FD_SIFTORDEROPS_WALK_ROWS))
    } else {
        ptr::null_mut()
    };
    let can_walk = !walk_fn.is_null();
    let r3 = nodes::relation_cost(rel);
    let (rows, tuples) = (f64::from_bits(r3[0]), f64::from_bits(r3[1]));
    let walked = if can_walk {
        let sel = (rows / tuples.max(1.0)).max(1e-9);
        f64::from_bits(invoke::f64_ptr_f64(walk_fn, p2u(spec), sel.to_bits())?)
    } else {
        -1.0
    };
    let scan_rel = crate::plan::host::pg::make_or_copy(26, rel as *mut _)? as u64;
    set::rel_target(scan_rel, rows_scan_target(rel, ix, spec)?);
    let vqual = unsafe { p2u((*spec).vqual) };
    let _ = invoke::call!(
        sift_agg_scan_price,
        void_ptr_ptr_ptr_i16_ptr_ptr_ptr,
        root,
        scan_rel,
        ix,
        0,
        vqual,
        p2u(open),
        p2u(scan)
    )?;
    let hf = if walked >= 0.0 {
        heap_fetch_cost(rel, walked.min(tuples))?
    } else {
        0.0
    };
    let cpu_op = snapshot::planner_settings().operator_cost;
    let (fed, nscan, nwalks) = rows_index_walk_cost(
        walked,
        tuples,
        rows,
        *open,
        *scan,
        hf,
        can_walk,
        SIFT_OPEN_PART_OPS,
        cpu_op,
    );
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
    if !crate::plan::cte::cols_api::plan_table_rs(p2u(p), relid)? || !rows_compile_impl(p, k)? {
        return Ok(false);
    }
    let ap = unsafe { &*p };
    let root = p2u(ap.root);
    let rel = p2u(ap.rel);
    let r0 = nodes::relation(rel as *const _);
    let r2 = nodes::relation_target(rel);
    let r3 = nodes::relation_cost(rel);
    let lead = if !ap.ops.is_null() {
        let ord = nodes::store_ops(ap.ops.cast())[1];
        if ord != 0 {
            let lf = u2p(fd_get(u2p(ord), FD_SIFTORDEROPS_LEAD_ATT));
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
        qual_row: f64::from_bits(invoke::call!(
            sift_agg_table_qual_cost,
            f64_ptr_u32_ptr,
            root,
            u64::from(relid),
            p2u(ap.spec.vqual)
        )?),
        tuples: f64::from_bits(r3[1]),
        rows: f64::from_bits(r3[0]),
        pages: r2[3] as f64,
        f_prune: f64::from_bits(invoke::call!(
            sift_agg_clause_prune,
            f64_ptr_ptr_i16,
            root,
            r0[3],
            i64::from(lead) as u64
        )?),
        row_frac: f64::from_bits(invoke::call!(
            sift_agg_rel_row_frac,
            f64_u32,
            u64::from(ap.relid)
        )?),
        groups: f64::from(k),
        f_join: 0.0,
        ncols_read: invoke::call!(sift_agg_spec_ncols_read, int_ptr, p2u(&raw const ap.spec))?
            as i64 as i32,
        natts: ((r0[0] >> 32) & 0xFFFF) as i16 as i32,
    };
    let mut open = 0.0f64;
    let _ = invoke::call!(
        sift_agg_scan_cost,
        void_ptr_ptr_ptr,
        p2u(&raw const in_c),
        p2u(&raw mut open),
        p2u(scan)
    )?;
    Ok(true)
}
fn rows_rel_path(
    root: u64,
    rel: u64,
    out_rel: u64,
    k: u32,
    from_store: bool,
) -> Result<u64, SiftError> {
    let parse = read::planner_parse(root);
    let r0 = nodes::relation(rel as *const _);
    let relid = nodes::rte(pg_try(116, &[r0[0] & 0xFFFF, root, 0, 0, 8])?[0])[1] as u32;
    let rows = f64::from_bits(nodes::relation_cost(rel)[0]);
    let limit = f64::from(k) - offset_rows(parse);
    let topk_lim = snapshot::expression_limits().topk_k as u32;
    let has_win = ((nodes::query(parse)[0] >> 3) & 1) != 0;
    if rows_limit_skip_check(k, SIFT_AGG_ROWS_ALL, topk_lim, limit, rows, has_win) {
        return Ok(0);
    }
    let mut scan = 0.0f64;
    if crate::ile::util::rel_owned_impl(relid, true)? {
        let mut p = CAggPlan::zeroed();
        p.root = u2p(root);
        p.rel = u2p(rel);
        p.out = u2p(out_rel);
        p.relid = relid;
        p.score_ok = true;
        p.batch_ok = true;
        p.rows_from_store = from_store;
        return if rows_table_scan(&raw mut p, relid, k, &mut scan)? {
            rows_path(&raw mut p, k, rows, scan, rows, 0, 0.0, 0.0)
        } else {
            Ok(0)
        };
    }
    let mut best = 0u64;
    for ix in list_to_vec(read::relopt_indexlist(rel))? {
        if !index_owned_impl(ix)? {
            continue;
        }
        let ix_oid = nodes::index(ix as *const _)[0] as u32;
        let mut p = CAggPlan::zeroed();
        p.root = u2p(root);
        p.rel = u2p(rel);
        p.out = u2p(out_rel);
        p.relid = ix_oid;
        p.index = u2p(ix);
        p.score_ok = true;
        p.batch_ok = true;
        p.rows_from_store = from_store;
        let irel = pg_try(94, &[0, u64::from(ix_oid)])?[0];
        crate::plan::cte::cols_api::plan_index_rs(p2u(&raw mut p), irel)?;
        let ok = rows_compile_impl(&raw mut p, k)?;
        let _ = pg_try(94, &[1, irel])?;
        if !ok {
            continue;
        }
        let (mut open, mut walks) = (0.0f64, false);
        let fed = rows_index_price_impl(
            root,
            rel,
            ix,
            &raw const p.spec,
            &mut open,
            &mut scan,
            &mut walks,
        )?;
        let path = rows_path(&raw mut p, k, rows, scan, fed, 0, 0.0, 0.0)?;
        if best == 0
            || f64::from_bits(read::path_total(path)) < f64::from_bits(read::path_total(best))
        {
            best = path;
        }
    }
    Ok(best)
}
fn rebind_path_parent(mut p: u64, rel: u64) {
    while p != 0 {
        set::path_parent(p, rel, 0);
        let t = tag_of(p);
        if t == TAG_SORT_PATH || t == TAG_INCSORT_PATH || t == TAG_PROJ_PATH {
            p = nodes::path_children(p as *const _)[0];
        } else {
            break;
        }
    }
}
fn add_star_join_rows_paths(
    root: u64,
    join: u64,
    dst: u64,
    k: u32,
    cut: u64,
) -> Result<(), SiftError> {
    let _ = invoke::call!(
        sift_agg_star_rows_paths,
        void_ptr_ptr_ptr_u32_ptr,
        root,
        join,
        dst,
        u64::from(k),
        cut
    )?;
    let _ = invoke::call!(
        sift_agg_join_rows_paths,
        void_ptr_ptr_ptr_u32_ptr,
        root,
        join,
        dst,
        u64::from(k),
        cut
    )?;
    Ok(())
}
pub fn add_rows_paths_impl(root: u64, input_rel: u64, output_rel: u64) -> Result<(), SiftError> {
    let parse = read::planner_parse(root);
    let f = nodes::query(parse)[0];
    let b = |bit: u32| ((f >> bit) & 1) != 0;
    if b(13) && b(14) && ((b(12) && !b(5)) || b(8)) {
        let msg = b"the query has DISTINCT or a set operation\0";
        let _ = invoke::call!(
            sift_agg_arm_refused_by,
            void_ptr_u32_ptr,
            p2u(SIFT_AGG_ARM_TOPN.as_ptr()),
            u64::from(AGG_REFUSE_TOPN_SHAPE),
            p2u(msg.as_ptr())
        )?;
        return Ok(());
    }
    let k = rows_k_of_impl(parse)?;
    if k == 0 || b(1) || b(9) || b(10) || b(4) || b(5) || b(8) || b(17) {
        return Ok(());
    }
    let p1 = nodes::planner_relations(root as *const _);
    if bms_membership(p1[1]) == 2 {
        let join = if b(3) {
            pg_try(116, &[root, p1[2], 0, 0, 1])?[0]
        } else {
            input_rel
        };
        if join != 0
            && ((nodes::relation(join as *const _)[0] >> 16) & 0xFF) as u32 == RELOPT_JOINREL
        {
            let cut = invoke::call!(sift_agg_join_cut_rels, ptr_ptr_ptr, root, output_rel)?;
            set::rel_target(
                output_rel,
                nodes::upper_target(root, snapshot::planner_constants().ordered),
            );
            add_star_join_rows_paths(root, join, output_rel, k, cut)?;
        }
        return Ok(());
    }
    let rel = pg_try(116, &[root, bms_singleton_member(p1[1])? as u64, 0, 0, 0])?[0];
    if unsafe { sift_agg_proj_sort_offered(u2p(rel)) } {
        return Ok(());
    }
    if partitioned_rel_ok_impl(root, rel)? {
        if b(3) {
            return Ok(());
        }
        set::rel_target(
            output_rel,
            nodes::upper_target(root, snapshot::planner_constants().ordered),
        );
        return add_rows_partition_paths_impl(root, rel, output_rel, k);
    }
    if !crate::ile::keys_src::base_rel_ok_impl(root as *mut _, rel as *mut _)? {
        return Ok(());
    }
    set::rel_target(
        output_rel,
        nodes::upper_target(root, snapshot::planner_constants().ordered),
    );
    let path = rows_rel_path(root, rel, output_rel, k, false)?;
    if path != 0 {
        let _ = pg_try(103, &[output_rel, path, 0, 0])?;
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
                let tc = p2u(sp.topk_count);
                invoke::call!(
                    sift_agg_topn_bound,
                    i64_ptr_ptr,
                    list_nth(tc, 0)?,
                    list_nth(tc, 1)?
                )? as i64
            } else if sp.topk == SIFT_AGG_ROWS_ALL {
                -2
            } else {
                i64::from(sp.topk)
            };
            let _ = invoke::call!(
                sift_agg_topn_explain,
                void_ptr_ptr_i64_bool_bool,
                p2u(es),
                p2u(sp.topn_desc),
                bound as u64,
                u64::from(sp.topk_ties),
                u64::from(sp.topk_ties)
            )?;
            let mut aggs = 0u64;
            for agg in list_to_vec(p2u(sp.agg_desc))? {
                aggs = lappend(aggs, nodes::string_value(agg)[0])?;
            }
            if aggs != 0 {
                let _ = pg_try(94, &[4, p2u(b"Aggregates\0".as_ptr()), aggs, p2u(es)])?;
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
            rows_add_impl(
                p,
                k,
                offered,
                fed,
                scan,
                p2u(dims),
                dims_startup,
                dims_total,
            )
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
            let scan_rel = crate::plan::host::pg::make_or_copy(26, p2u(rel) as *mut _)? as u64;
            if (*spec).rows {
                let ix = nodes::relation_source(p2u(s))[2];
                set::rel_target(scan_rel, rows_scan_target(p2u(rel), ix, spec)?);
            }
            let _ = invoke::call!(
                sift_agg_source_scan_price,
                void_ptr_ptr_ptr_i16_ptr_ptr,
                p2u(root),
                scan_rel,
                p2u(s),
                0,
                p2u(open),
                p2u(total)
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
            let fed =
                rows_index_price_impl(p2u(root), p2u(rel), p2u(ix), spec, &mut o, &mut sc, &mut w)?;
            *open = o;
            *scan = sc;
            sift_pg_base::guard::write_opt(walks, w);
            Ok(fed)
        })
    }
}
pub unsafe extern "C" fn sift_agg_rows_store_path(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
) -> *mut c_void {
    u2p(unsafe {
        run_pg(0u64, || {
            let (ru, relu) = (p2u(root), p2u(rel));
            let parse = read::planner_parse(ru);
            let f = nodes::query(parse)[0];
            let b = |bit: u32| ((f >> bit) & 1) != 0;
            if !b(13) || b(4) || b(17) {
                return Ok(0);
            }
            let kind = ((nodes::relation(relu as *const _)[0] >> 16) & 0xFF) as u32;
            if kind == RELOPT_JOINREL {
                if b(3) {
                    return Ok(0);
                }
                let tmp = crate::plan::host::pg::make_or_copy(26, relu as *mut _)? as u64;
                set::paths(tmp, 0, 1);
                let cut = invoke::call!(sift_agg_join_cut_rels, ptr_ptr_ptr, ru, relu)?;
                add_star_join_rows_paths(ru, relu, tmp, SIFT_AGG_ROWS_ALL, cut)?;
                let mut best = 0u64;
                for p in list_to_vec(read::relopt_pathlist(tmp))? {
                    if best == 0
                        || f64::from_bits(read::path_total(p))
                            < f64::from_bits(read::path_total(best))
                    {
                        best = p;
                    }
                }
                if best != 0 {
                    rebind_path_parent(best, relu);
                }
                return Ok(best);
            }
            if kind != RELOPT_BASEREL
                || !crate::ile::keys_src::base_rel_ok_impl(ru as *mut _, relu as *mut _)?
            {
                return Ok(0);
            }
            rows_rel_path(ru, relu, relu, SIFT_AGG_ROWS_ALL, true)
        })
    })
}
#[unsafe(no_mangle)]
pub static sift_vtbl_agg_plan_plan_tail_topn_rows: sift_pg_base::FnTable<4> =
    sift_pg_base::FnTable([
        sift_agg_rows_explain as *const ::core::ffi::c_void,
        sift_agg_rows_index_price as *const ::core::ffi::c_void,
        sift_agg_rows_source_scan_price as *const ::core::ffi::c_void,
        sift_agg_rows_store_path as *const ::core::ffi::c_void,
    ]);
