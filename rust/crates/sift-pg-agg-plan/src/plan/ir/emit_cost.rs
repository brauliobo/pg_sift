use crate::hooks::sift_f2d_granule_rows;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::star::{SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SIFT_STAR_MAX_PAY, SSC_STR};
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::support::pg_call;
use crate::plan::bridge::support::{
    agg_plan_fields, index_key_at, page_cost_or_alignment, path_fields, plan_fields, planned_statement_fields,
    prunes_partitions_at_start, relation_tuples_or_operator_cost, set_left_plan, set_list_item, set_plan_tree,
    set_right_plan, set_subquery_plan, sift_agg_rel_card_view, sift_star_chunks, sift_star_parts_split,
    sift_store_ops_for_oid, spec_part_source,
};
use crate::plan::cost::scope::{
    SiftRsPartLeafPrice, SiftRsStarDimPassIn, sift_rs_price_partitioned_scan, sift_rs_star_pass_cost,
    sift_rs_star_str_bytes,
};
use crate::plan::cte::trial::sift_rs_rank_sort_eligible;
use crate::plan::ir::emit::*;
use crate::plan::scope::scan_shell::{sift_star_cls_of_type, sift_star_shape_of};
use crate::plan::star::exec::{sift_star_dense_est, sift_star_table_est};
use crate::plan::star::row::sift_star_int_width;
use crate::plan::star::run_exports::sift_agg_star_budget;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggExt;
use sift_pg_agg_abi::plan_star::CSiftStarShape;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg as sys;
/* ---- 2. Partitioned Scan Pricing ---- */
fn leaves_alike(p: &CAggPlan, part_leaves: PgListRef<'_, sys::Node>) -> Result<bool, SiftError> {
    let p_raw = ptr::from_ref(p).cast::<sift_abi::PgNode>();
    let lead = part_leaves.iter().flatten().next().map_or(ptr::null_mut(), |n| n.as_ptr().cast());
    let m0 = spec_part_source(p_raw, lead, 0);
    let oid0 = (m0 >> 32) as u32;
    let tbl0 = (m0 & 1) != 0;
    let nc0 = ((m0 >> 8) & 0xff) as i32;
    let nkc0 = ((m0 >> 16) & 0xff) as i32;
    let ops_for = |oid, tbl| unsafe { sift_store_ops_for_oid(oid, tbl) };
    let ops0 = ops_for(oid0, tbl0);
    for (k, leaf_r) in part_leaves.iter().flatten().enumerate() {
        let leaf = leaf_r.as_ptr().cast::<sift_abi::PgNode>();
        let mk = spec_part_source(p_raw, leaf, k as i64);
        let oid = (mk >> 32) as u32;
        let tbl = (mk & 1) != 0;
        if ops_for(oid, tbl) != ops0 || tbl != tbl0 {
            return Ok(false);
        }
        if tbl {
            continue;
        }
        let nc = ((mk >> 8) & 0xff) as i32;
        let nkc = ((mk >> 16) & 0xff) as i32;
        if (mk & 2) != 0 || (mk & 4) != 0 || nc != nc0 || nkc != nkc0 {
            return Ok(false);
        }
        let top_att = |rel: *mut sift_abi::PgNode, k: u64| -> Result<i64, SiftError> {
            let mut att = k as i64;
            planner::call_host(|e| unsafe {
                planner::sift_pg_plan_agg_top_attno_of(p_raw.cast_mut(), rel, &raw mut att, e)
            })?;
            Ok(att)
        };
        for c in 0..nc {
            let k1 = index_key_at(leaf, crate::pg::u64_const::<sift_abi::PgNode>(u64::from(oid)), i64::from(c));
            let k0 = index_key_at(lead, crate::pg::u64_const::<sift_abi::PgNode>(u64::from(oid0)), i64::from(c));
            if top_att(leaf, k1)? != top_att(lead, k0)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
fn price_leaf_one(
    p: &CAggPlan,
    leaf: PgRef<'_, sys::Node>,
    k: c_int,
    kind: c_int,
    groups: f64,
    out: &mut SiftRsPartLeafPrice,
) -> Result<(), SiftError> {
    planner::call_host(|e| unsafe {
        planner::sift_pg_plan_agg_spec_of_source(
            ptr::from_ref(p).cast_mut().cast(),
            leaf.as_ptr().cast(),
            ptr::from_mut(out).cast(),
            i64::from(k),
            i64::from(kind),
            groups.to_bits(),
            e,
        )
    })
}
fn sum_leaves_rs(p: &CAggPlan, kind: c_int, groups: f64) -> Result<(f64, f64, f64), SiftError> {
    let p_raw = ptr::from_ref(p).cast::<sift_abi::PgNode>();
    let mut pi = [ptr::null_mut::<PgList>(); 16];
    let _ = agg_plan_fields(p_raw, pi.as_mut_ptr().cast());
    let part_leaves = unsafe { PgListRef::<sys::Node>::from_raw(pi[3].cast()) };
    let n = part_leaves.len() as c_int;
    let alike = n > 8 && leaves_alike(p, part_leaves)?;
    let start_prune = prunes_partitions_at_start(p_raw) != 0;
    let prune_share = if start_prune {
        let mut bits = 0;
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_agg_part_prune_start_share(p_raw.cast_mut(), i64::from(n), &raw mut bits, e)
        })?;
        f64::from_bits(bits)
    } else {
        1.0
    };
    let mut leaves = vec![SiftRsPartLeafPrice::default(); part_leaves.len()];
    if alike {
        let (mut min_i, mut max_i, med_i) = (0usize, 0usize, part_leaves.len() / 2);
        let (mut min_l, mut max_l, mut med_l) = (None, None, None);
        let (mut min_t, mut max_t) = (-1.0f64, -1.0f64);
        for (k, leaf) in part_leaves.iter().flatten().enumerate() {
            let t = f64::from_bits(relation_tuples_or_operator_cost(leaf.as_ptr().cast())).max(0.0);
            leaves[k].tuples = t;
            if k == 0 || t < min_t {
                min_t = t;
                min_i = k;
                min_l = Some(leaf);
            }
            if k == 0 || t > max_t {
                max_t = t;
                max_i = k;
                max_l = Some(leaf);
            }
            if k == med_i {
                med_l = Some(leaf);
            }
        }
        if let Some(l) = min_l {
            price_leaf_one(p, l, min_i as c_int, kind, groups, &mut leaves[min_i])?;
        }
        if med_i != min_i
            && med_i != max_i
            && let Some(l) = med_l
        {
            price_leaf_one(p, l, med_i as c_int, kind, groups, &mut leaves[med_i])?;
        }
        if max_i != min_i
            && let Some(l) = max_l
        {
            price_leaf_one(p, l, max_i as c_int, kind, groups, &mut leaves[max_i])?;
        }
        let tmpl = leaves[med_i];
        for l in &mut leaves {
            if l.alone == 0.0 && l.open == 0.0 && l.run == 0.0 {
                let tups = l.tuples;
                *l = tmpl;
                l.tuples = tups;
            }
        }
    } else {
        for (k, (leaf, slot)) in part_leaves.iter().flatten().zip(leaves.iter_mut()).enumerate() {
            price_leaf_one(p, leaf, k as c_int, kind, groups, slot)?;
        }
    }
    let cpu_op = f64::from_bits(relation_tuples_or_operator_cost(ptr::null()));
    let (startup, total, rows) =
        sift_rs_price_partitioned_scan(&leaves, alike, start_prune.then_some(prune_share), cpu_op)
            .unwrap_or((0.0, 0.0, 0.0));
    Ok((startup, total, rows))
}
/// Rows of the partitions and the price to read them.
pub(crate) fn partition_rows_cost(p: &CAggPlan) -> Result<(f64, f64), SiftError> {
    let (_, price, rows) = sum_leaves_rs(p, 2, 0.0)?;
    Ok((rows, price))
}
/// The price of the scan that the plan `p` reads its rows from, null without one.
pub unsafe fn plan_bound_scan(p: *mut c_void) -> Result<*const sift_abi::PgNode, sift_host::SiftError> {
    let mut pi = [ptr::null_mut::<sift_abi::PgNode>(); 16];
    let _ = agg_plan_fields(p.cast_const().cast(), pi.as_mut_ptr().cast());
    if !pi[5].is_null() || pi[2].is_null() || !pi[3].is_null() {
        return Ok(ptr::null());
    }
    if !pi[4].is_null() {
        return Ok(pi[4]);
    }
    let mut price = ptr::null_mut();
    planner::call_host(|e| unsafe { planner::sift_pg_plan_agg_agg_price(p.cast(), &raw mut price, 1, e) })?;
    Ok(price)
}
pub unsafe extern "C" fn sift_agg_plan_bound_scan(p: *mut c_void) -> *const c_void {
    let mut price = ptr::null();
    pg_call(|| {
        price = unsafe { plan_bound_scan(p) }?;
        Ok(())
    });
    price.cast()
}
pub unsafe extern "C" fn sift_agg_plan_read_share(p: *const c_void, join_rows: f64) -> f64 {
    unsafe {
        let mut pi = [0u64; 16];
        let _ = agg_plan_fields(p.cast(), pi.as_mut_ptr().cast());
        let mut read = 1.0f64;
        let key_runs = pi[8] as i64 as i32;
        let key_share = f64::from_bits(pi[9]);
        if key_runs > 0 {
            let v = sift_agg_rel_card_view(pi[6] as u32, pi[5] != 0);
            let granules = if !v.is_null() {
                (&*v).total_granules.max(1) as f64
            } else {
                let gr = sift_f2d_granule_rows() as f64;
                (f64::from_bits(pi[12]).max(1.0) / gr).ceil().max(1.0)
            };
            read = (key_share + f64::from(key_runs) / granules).min(1.0);
        }
        let has_route = pi[10] != 0;
        let route_share = f64::from_bits(pi[11]);
        if has_route && (key_runs == 0 || route_share >= 0.0) {
            let elem_mult = if pi[15] != 0 { f64::from_bits(pi[14]).max(1.0) } else { 1.0 };
            let denom = (f64::from_bits(pi[13]) * elem_mult).max(1.0);
            let mut rshare = read;
            pg_global::result(|| {
                let mut share = (join_rows / denom).min(1.0).to_bits();
                planner::call_host(|e| {
                    planner::sift_pg_plan_agg_scope_plan_route_share(p as *mut sift_abi::PgNode, &raw mut share, e)
                })?;
                rshare = f64::from_bits(share);
                Ok(())
            });
            read = read.min(rshare);
        }
        read
    }
}
pub(crate) fn plan_rows_scan_price(p: &CAggPlan, join_rows: f64) -> Result<f64, SiftError> {
    let p_raw = ptr::from_ref(p).cast::<sift_abi::PgNode>();
    let mut pi = [0u64; 16];
    let _ = agg_plan_fields(p_raw, pi.as_mut_ptr().cast());
    let (open, scan) = if pi[3] != 0 {
        let (open, scan, _) = sum_leaves_rs(p, 1, 0.0)?;
        (open, scan)
    } else {
        planner::agg_rows_source_scan_price(p_raw.cast_mut(), 0, 0)?
    };
    let share = unsafe { sift_agg_plan_read_share(p_raw.cast(), join_rows) };
    Ok(open + (scan - open) * share)
}
pub(crate) fn plan_scan_cost_impl(p: &CAggPlan, groups: f64) -> Result<(f64, f64), SiftError> {
    let p_raw = ptr::from_ref(p).cast::<sift_abi::PgNode>();
    let mut pi = [0u64; 16];
    let _ = agg_plan_fields(p_raw, pi.as_mut_ptr().cast());
    let (open, mut scan) = if pi[3] != 0 {
        let (open, scan, _) = sum_leaves_rs(p, 0, groups)?;
        (open, scan)
    } else {
        planner::agg_rows_source_scan_price(p_raw.cast_mut(), groups.to_bits(), 1)?
    };
    if pi[7] != 0 {
        let (mut touch_b, mut tc_b) = (0, 0);
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_agg_text_cost(p_raw.cast_mut(), &raw mut touch_b, &raw mut tc_b, e)
        })?;
        scan = (scan * f64::from_bits(touch_b) + f64::from_bits(tc_b)).max(open);
    }
    Ok((open, scan))
}
/* ---- 3. Star-Join Dimension & Pass Costing ---- */
fn star_str_bytes(sh: &CSiftStarShape, width: f64) -> f64 {
    let mut kcls = [0u8; SIFT_STAR_MAX_KEYS];
    let mut pcls = [0u8; SIFT_STAR_MAX_PAY];
    for k in 0..(sh.nkeys as usize) {
        kcls[k] = u8::from(sh.kcls[k] == SSC_STR);
    }
    for c in 0..(sh.npay as usize) {
        pcls[c] = u8::from(sh.pcls[c] == SSC_STR);
    }
    let max_align = f64::from_bits(page_cost_or_alignment(ptr::null()));
    unsafe { sift_rs_star_str_bytes(kcls.as_ptr(), sh.nkeys as u32, pcls.as_ptr(), sh.npay as u32, width, max_align) }
}
pub(crate) unsafe fn star_dim_bytes(
    mode: u32,
    ktype: u32,
    ptypes: &[u32],
    rows: f64,
    width: f64,
    span: f64,
    budget: u64,
) -> f64 {
    let mut sh: CSiftStarShape = FromZeros::new_zeroed();
    sh.mode = mode;
    sh.nkeys = 1;
    sh.npay = ptypes.len() as c_int;
    sh.budget = budget;
    sh.lo_inc = true;
    sh.hi_inc = true;
    sh.kcls[0] = sift_star_cls_of_type(ktype);
    for (c, &pt) in ptypes.iter().enumerate() {
        sh.pcls[c] = sift_star_cls_of_type(pt);
        sh.pwidth[c] = sift_star_int_width(pt);
    }
    let strs = star_str_bytes(&sh, width);
    unsafe { sift_star_dense_est(&sh, rows, span, strs) }
}
fn star_dim_bytes_and_reads(ext: &CSiftAggExt, d: c_int, rows: f64, width: f64) -> Result<(f64, f64, f64), SiftError> {
    let (ndims, span) = (ext.ndims, ext.dim[d as usize].span);
    let mut max_u = 0;
    planner::call_host(|e| unsafe { planner::sift_pg_plan_limit(&raw mut max_u, e) })?;
    let maxparts = max_u as f64;
    let mut sh: CSiftStarShape = FromZeros::new_zeroed();
    let (budget, strs, mut bytes) = unsafe {
        let budget = sift_agg_star_budget(ndims);
        sift_star_shape_of(ext, d, budget, &mut sh);
        let strs = star_str_bytes(&sh, width);
        let bytes = if span > 0.0 { sift_star_dense_est(&sh, rows, span, strs) } else { -1.0 };
        (budget, strs, bytes)
    };
    if bytes < 0.0 {
        bytes = sift_star_table_est(&sh, rows, strs);
    }
    let mut passes = 1.0f64;
    if bytes > budget as f64 {
        if !sift_star_parts_split(&sh) {
            passes = if sift_star_chunks(sh.mode, sh.on) { (bytes / budget as f64).ceil() } else { 1.0 };
        } else {
            passes = core::iter::successors(Some(2.0f64), |&p| {
                (p < maxparts && sift_star_table_est(&sh, rows / p, strs) > (budget as f64) / 2.0).then_some(p * 2.0)
            })
            .last()
            .unwrap_or(2.0);
        }
    }
    Ok((1.0, passes, bytes))
}
pub unsafe fn sift_agg_star_reads(ext: &CSiftAggExt, d: c_int, rows: f64, width: f64) -> (f64, Option<f64>) {
    let mut result = (1.0, None);
    pg_call(|| {
        let (reads, passes, _) = star_dim_bytes_and_reads(ext, d, rows, width)?;
        result = (reads, Some(passes));
        Ok(())
    });
    result
}
pub(crate) fn star_pass_cost_impl(
    ext: Option<&CSiftAggExt>,
    children: PgListRef<'_, sys::Node>,
    scan: f64,
) -> Result<(f64, f64), SiftError> {
    aggregate_pass_cost(ext, |ext| star_pass_cost(ext, children, scan))
}

pub fn aggregate_pass_cost(
    ext: Option<&CSiftAggExt>,
    price: impl FnOnce(&CSiftAggExt) -> Result<(f64, f64), SiftError>,
) -> Result<(f64, f64), SiftError> {
    ext.map_or(Ok((1.0, 0.0)), price)
}

fn star_pass_cost(ext: &CSiftAggExt, children: PgListRef<'_, sys::Node>, scan: f64) -> Result<(f64, f64), SiftError> {
    let n = children.len();
    let mut dims = [SiftRsStarDimPassIn { reads: 0.0, parts: 0.0, bytes: 0.0, reread_cost: 0.0 }; SIFT_STAR_MAX_DIMS];
    for (d, (slot, child)) in dims.iter_mut().zip(children.iter().flatten()).enumerate() {
        let mut pi = [0u64; 6];
        let _ = path_fields(child.as_ptr().cast(), pi.as_mut_ptr().cast());
        let (reads, parts, bytes) =
            star_dim_bytes_and_reads(ext, d as i32, f64::from_bits(pi[0]), (pi[1] as i64) as f64)?;
        let mut reread_bits = 0;
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_strip_disable_cost(child.as_ptr().cast(), &raw mut reread_bits, e)
        })?;
        *slot = SiftRsStarDimPassIn { reads, parts, bytes, reread_cost: f64::from_bits(reread_bits) };
    }
    let seq_cost = f64::from_bits(page_cost_or_alignment(1usize as *const sift_abi::PgNode));
    let (mut passes, mut cost) = (1.0, 0.0);
    if unsafe { sift_rs_star_pass_cost(dims.as_ptr(), n as u32, scan, seq_cost, &mut passes, &mut cost) } {
        Ok((passes, cost))
    } else {
        Ok((passes, -1.0))
    }
}
/* ---- 4. Rank Sort Plan Rewriter ---- */
fn rank_sort_ok(child: PgRef<'_, sys::Node>, pi: &[u64; 10], bound: bool, parallel: bool) -> Result<bool, SiftError> {
    unsafe {
        let num_cols = pi[6] as i64 as i32;
        let col_idx = crate::pg::u64_const::<i16>(pi[7]);
        let sort_ops = crate::pg::u64_const::<u32>(pi[8]);
        let colls = crate::pg::u64_const::<u32>(pi[9]);
        let mut keys_ok = (1..=RANK_MAX_KEYS).contains(&num_cols);
        for i in 0..(num_cols.max(0) as usize) {
            if !keys_ok {
                break;
            }
            let op = opt_slice(sort_ops, num_cols as usize)[i];
            let att = opt_slice(col_idx, num_cols as usize)[i];
            if op == 0 {
                keys_ok = false;
                break;
            }
            let mut found = 0;
            planner::call_host(|e| {
                planner::sift_pg_plan_get_tle_by_resno(child.as_ptr().cast(), i64::from(att), &raw mut found, e)
            })?;
            if found == 0 {
                keys_ok = false;
            }
        }
        let single_int_cmp = if keys_ok && num_cols == 1 {
            let mut ok_cmp = 0;
            planner::call_host(|e| {
                planner::sift_pg_plan_prepare_sort_support_ordering(
                    u64::from(*sort_ops),
                    u64::from(*colls),
                    &raw mut ok_cmp,
                    e,
                )
            })?;
            ok_cmp != 0
        } else {
            false
        };
        Ok(sift_rs_rank_sort_eligible(crate::plan::cte::trial::SiftRsRankSortEligibleArgs {
            bound,
            parallel,
            plan_rows: f64::from_bits(pi[3]),
            min_rows: SIFT_RANK_MIN_ROWS,
            num_cols,
            max_keys: RANK_MAX_KEYS,
            all_keys_ok: keys_ok,
            single_int_cmp,
        }))
    }
}
fn rank_walk_list(plans: PgListRef<'_, sys::Node>, parallel: bool) -> Result<(), SiftError> {
    for (i, p) in plans.iter().enumerate() {
        let np = rank_walk(p, false, parallel)?;
        let _ = set_list_item(plans.as_ptr().cast(), np, 10 + i as i64);
    }
    Ok(())
}
fn rank_walk(p: Option<PgRef<'_, sys::Node>>, bound: bool, parallel: bool) -> Result<*mut sift_abi::PgNode, SiftError> {
    let Some(node_r) = p else {
        return Ok(ptr::null_mut());
    };
    let p_raw = node_r.as_ptr().cast::<sift_abi::PgNode>();
    let mut pi = [0u64; 10];
    let _ = plan_fields(p_raw, pi.as_mut_ptr().cast());
    let tag = pi[5];
    let below = tag == 1 || (bound && matches!(tag, 2 | 3 | 4 | 5));
    let par = parallel || matches!(tag, 4 | 5);
    let child = |slot: usize| unsafe { PgRef::from_raw(crate::pg::node_ptr(pi[slot]).cast()) };
    let lt = rank_walk(child(0), below, par)?;
    let _ = set_left_plan(p_raw, lt);
    let rt = rank_walk(child(1), false, par)?;
    let _ = set_right_plan(p_raw, rt);
    match tag {
        2 => {
            let sub = rank_walk(child(6), below, par)?;
            let _ = set_subquery_plan(p_raw, sub);
        }
        6..=8 => rank_walk_list(unsafe { PgListRef::from_raw(crate::pg::u64_ptr::<sys::List>(pi[6])) }, par)?,
        9 => {
            if let Some(lt_r) = unsafe { PgRef::from_raw(lt.cast()) }
                && rank_sort_ok(lt_r, &pi, bound, par)?
            {
                let mut node = ptr::null_mut();
                planner::call_host(|e| unsafe { planner::sift_pg_plan_make_node(p_raw, &raw mut node, e) })?;
                return Ok(node);
            }
        }
        _ => {}
    }
    Ok(p_raw)
}
pub unsafe extern "C" fn sift_agg_rank_sorts(stmt: *mut c_void) {
    pg_call(|| {
        let mut si = [ptr::null_mut::<PgList>(); 3];
        let _ = planned_statement_fields(stmt.cast_const().cast(), si.as_mut_ptr().cast());
        let (tree, subs) = unsafe { (PgRef::from_raw(si[0].cast()), PgListRef::<sys::Node>::from_raw(si[1].cast())) };
        let top = rank_walk(tree, false, false)?;
        let _ = set_plan_tree(stmt.cast_const().cast(), top);

        let par_needed = !si[2].is_null();
        for (i, sp) in subs.iter().enumerate() {
            let par = if par_needed && let Some(sp_r) = sp {
                let mut pi = [0u64; 10];
                let _ = plan_fields(sp_r.as_ptr().cast(), pi.as_mut_ptr().cast());
                pi[4] != 0
            } else {
                false
            };
            let nsp = rank_walk(sp, false, par)?;
            let _ = set_list_item(subs.as_ptr().cast(), nsp, 10 + i as i64);
        }
        Ok(())
    });
}
