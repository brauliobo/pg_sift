use crate::hooks::sift_f2d_granule_rows;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::star::{SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SIFT_STAR_MAX_PAY, SSC_STR};
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::support::pg_call;
use crate::plan::bridge::support::{
    agg_plan_fields, cpu_operator_cost, index_key_at, max_align_f64, prunes_partitions_at_start, seq_page_cost,
    set_left_plan, set_list_item, set_plan_tree, set_right_plan, set_subquery_plan, sift_agg_rel_card_view,
    sift_star_chunks, sift_star_parts_split, spec_part_source, store_ops_for_oid,
};
use crate::plan::cost::scope::{
    SiftRsPartLeafPrice, SiftRsStarDimPassIn, sift_rs_price_partitioned_scan, sift_rs_star_pass_cost,
    sift_rs_star_str_bytes,
};
use crate::plan::cte::trial::sift_rs_rank_sort_eligible;
use crate::plan::ir::emit::*;
use crate::plan::scope::scan_shell::{sift_star_cls_of_type, star_shape};
use crate::plan::star::exec::{sift_star_dense_est, sift_star_table_est};
use crate::plan::star::row::sift_star_int_width;
use crate::plan::star::run_exports::sift_agg_star_budget;
use core::ffi::{c_int, c_void};
use core::ptr;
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
    let Some(lead) = part_leaves.get(0).and_then(PgRef::cast::<sys::RelOptInfo>) else {
        return Ok(false);
    };
    let m0 = spec_part_source(p, lead, 0);
    let oid0 = (m0 >> 32) as u32;
    let tbl0 = (m0 & 1) != 0;
    let nc0 = ((m0 >> 8) & 0xff) as i32;
    let nkc0 = ((m0 >> 16) & 0xff) as i32;
    let ops0 = store_ops_for_oid(oid0, tbl0)?;
    for (k, leaf) in part_leaves.of::<sys::RelOptInfo>().enumerate() {
        let mk = spec_part_source(p, leaf, k);
        let oid = (mk >> 32) as u32;
        let tbl = (mk & 1) != 0;
        if store_ops_for_oid(oid, tbl)? != ops0 || tbl != tbl0 {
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
        let top_att = |rel: PgRef<'_, sys::RelOptInfo>, k: u64| -> Result<i64, SiftError> {
            let mut att = k as i64;
            planner::call_host(|e| unsafe {
                planner::sift_pg_plan_agg_top_attno_of(
                    ptr::from_ref(p).cast_mut().cast(),
                    rel.as_ptr().cast(),
                    &raw mut att,
                    e,
                )
            })?;
            Ok(att)
        };
        for c in 0..(nc as usize) {
            let k1 = index_key_at(leaf, oid, c);
            let k0 = index_key_at(lead, oid0, c);
            if top_att(leaf, k1)? != top_att(lead, k0)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
fn price_leaf_one(
    p: &CAggPlan,
    leaf: PgRef<'_, sys::RelOptInfo>,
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
    let part_leaves = p.partition_leaves();
    let n = part_leaves.len() as c_int;
    let alike = n > 8 && leaves_alike(p, part_leaves)?;
    let start_prune = prunes_partitions_at_start(p);
    let prune_share = if start_prune {
        let mut bits = 0;
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_agg_part_prune_start_share(
                ptr::from_ref(p).cast_mut().cast(),
                i64::from(n),
                &raw mut bits,
                e,
            )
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
        for (k, leaf) in part_leaves.of::<sys::RelOptInfo>().enumerate() {
            let t = leaf.tuples().max(0.0);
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
        if let Some(leaf) = min_l {
            price_leaf_one(p, leaf, min_i as c_int, kind, groups, &mut leaves[min_i])?;
        }
        if med_i != min_i
            && med_i != max_i
            && let Some(leaf) = med_l
        {
            price_leaf_one(p, leaf, med_i as c_int, kind, groups, &mut leaves[med_i])?;
        }
        if max_i != min_i
            && let Some(leaf) = max_l
        {
            price_leaf_one(p, leaf, max_i as c_int, kind, groups, &mut leaves[max_i])?;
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
        for (k, (leaf, slot)) in part_leaves.of::<sys::RelOptInfo>().zip(leaves.iter_mut()).enumerate() {
            price_leaf_one(p, leaf, k as c_int, kind, groups, slot)?;
        }
    }
    let cpu_op = cpu_operator_cost();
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
pub(crate) fn plan_bound_scan(
    p: &mut CAggPlan,
) -> Result<Option<PgRef<'_, sift_pg_agg_exec::abi::cost::CSiftAggAggPrice>>, SiftError> {
    if p.is_table || p.inputs().source_index.is_none() || !p.partition_leaves().is_empty() {
        return Ok(None);
    }
    if p.inputs().price.is_none() {
        let mut price = ptr::null_mut();
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_agg_agg_price(ptr::from_mut(p).cast(), &raw mut price, 1, e)
        })?;
    }
    Ok(p.inputs().price)
}
pub unsafe extern "C" fn sift_agg_plan_bound_scan(p: *mut c_void) -> *const c_void {
    let Some(plan) = (unsafe { p.cast::<CAggPlan>().as_mut() }) else { return ptr::null() };
    let mut price = ptr::null();
    pg_call(|| {
        price = plan_bound_scan(plan)?.map_or(ptr::null(), |v| v.as_ptr().cast_const().cast());
        Ok(())
    });
    price
}
pub unsafe extern "C" fn sift_agg_plan_read_share(p: *const c_void, join_rows: f64) -> f64 {
    unsafe {
        let Some(plan) = p.cast::<CAggPlan>().as_ref() else { return 1.0 };
        plan_read_share(plan, join_rows)
    }
}
fn plan_read_share(plan: &CAggPlan, join_rows: f64) -> f64 {
    unsafe {
        let pi = agg_plan_fields(plan);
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
                    planner::sift_pg_plan_agg_scope_plan_route_share(
                        ptr::from_ref(plan).cast_mut().cast(),
                        &raw mut share,
                        e,
                    )
                })?;
                rshare = f64::from_bits(share);
                Ok(())
            });
            read = read.min(rshare);
        }
        read
    }
}
pub(crate) fn plan_rows_scan_price(p: &mut CAggPlan, join_rows: f64) -> Result<f64, SiftError> {
    let (open, scan) = if !p.partition_leaves().is_empty() {
        let (open, scan, _) = sum_leaves_rs(p, 1, 0.0)?;
        (open, scan)
    } else {
        planner::agg_rows_source_scan_price(p, 0, 0)?
    };
    let share = plan_read_share(p, join_rows);
    Ok(open + (scan - open) * share)
}
pub(crate) fn plan_scan_cost_impl(p: &mut CAggPlan, groups: f64) -> Result<(f64, f64), SiftError> {
    let (open, mut scan) = if !p.partition_leaves().is_empty() {
        let (open, scan, _) = sum_leaves_rs(p, 0, groups)?;
        (open, scan)
    } else {
        planner::agg_rows_source_scan_price(p, groups.to_bits(), 1)?
    };
    if p.inputs().has_text {
        let (mut touch_b, mut tc_b) = (0, 0);
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_agg_text_cost(ptr::from_mut(p).cast(), &raw mut touch_b, &raw mut tc_b, e)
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
    let max_align = max_align_f64();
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
    let budget = unsafe { sift_agg_star_budget(ndims) };
    let sh = star_shape(ext, d as usize, budget)?;
    let (strs, mut bytes) = unsafe {
        let strs = star_str_bytes(&sh, width);
        let bytes = if span > 0.0 { sift_star_dense_est(&sh, rows, span, strs) } else { -1.0 };
        (strs, bytes)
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
        let path = unsafe { PgRef::<sys::Path>::from_raw(child.as_ptr().cast()) };
        let (rows, width) = path.map_or((0.0, 0), |p| (p.rows(), p.pathtarget().map_or(0, PgRef::width)));
        let (reads, parts, bytes) = star_dim_bytes_and_reads(ext, d as i32, rows, f64::from(width))?;
        let mut reread_bits = 0;
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_strip_disable_cost(child.as_ptr().cast(), &raw mut reread_bits, e)
        })?;
        *slot = SiftRsStarDimPassIn { reads, parts, bytes, reread_cost: f64::from_bits(reread_bits) };
    }
    let seq_cost = seq_page_cost();
    let (mut passes, mut cost) = (1.0, 0.0);
    if unsafe { sift_rs_star_pass_cost(dims.as_ptr(), n as u32, scan, seq_cost, &mut passes, &mut cost) } {
        Ok((passes, cost))
    } else {
        Ok((passes, -1.0))
    }
}
/* ---- 4. Rank Sort Plan Rewriter ---- */
fn rank_sort_ok(
    sort: PgRef<'_, sys::Sort>,
    child: PgRef<'_, sys::Plan>,
    bound: bool,
    parallel: bool,
) -> Result<bool, SiftError> {
    let num_cols = sort.num_cols();
    let col_idx = sort.sort_col_idx();
    let sort_ops = sort.sort_operators();
    let colls = sort.collations();
    let mut keys_ok = (1..=RANK_MAX_KEYS).contains(&num_cols);
    for i in 0..(num_cols.max(0) as usize) {
        if !keys_ok {
            break;
        }
        let op = unsafe { opt_slice(sort_ops, num_cols as usize) }[i];
        let att = unsafe { opt_slice(col_idx, num_cols as usize) }[i];
        if op == 0 {
            keys_ok = false;
            break;
        }
        let mut found = 0;
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_get_tle_by_resno(child.as_ptr().cast(), i64::from(att), &raw mut found, e)
        })?;
        if found == 0 {
            keys_ok = false;
        }
    }
    let single_int_cmp = if keys_ok && num_cols == 1 {
        let mut ok_cmp = 0;
        planner::call_host(|e| unsafe {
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
        plan_rows: sort.plan().plan_rows(),
        min_rows: SIFT_RANK_MIN_ROWS,
        num_cols,
        max_keys: RANK_MAX_KEYS,
        all_keys_ok: keys_ok,
        single_int_cmp,
    }))
}
fn rank_walk_list(plans: PgListRef<'_, sys::Node>, parallel: bool) -> Result<(), SiftError> {
    for (i, item) in plans.iter().enumerate() {
        let Some(item) = item else { continue };
        let Some(plan) = item.cast::<sys::Plan>() else { continue };
        if let Some(np) = rank_walk(Some(plan), false, parallel)?
            && np.as_ptr() != plan.as_ptr()
        {
            set_list_item(plans, i, Some(np.node()));
        }
    }
    Ok(())
}
const T_GATHER_MERGE: sys::NodeTag = sys::NodeTag(sys::NodeTag::T_Gather.0 + 1);
const _: () = assert!(sys::NodeTag::T_Gather.0 + 2 == sys::NodeTag::T_Hash.0);

fn rank_walk<'a>(
    plan: Option<PgRef<'a, sys::Plan>>,
    bound: bool,
    parallel: bool,
) -> Result<Option<PgRef<'a, sys::Plan>>, SiftError> {
    let Some(p) = plan else {
        return Ok(None);
    };
    let tag = p.tag();
    let is_par = matches!(tag, sys::NodeTag::T_Gather | T_GATHER_MERGE);
    let below = tag == sys::NodeTag::T_Limit
        || (bound
            && matches!(
                tag,
                sys::NodeTag::T_SubqueryScan | sys::NodeTag::T_Result | sys::NodeTag::T_Gather | T_GATHER_MERGE
            ));
    let par = parallel || is_par;
    let lt = rank_walk(p.lefttree(), below, par)?;
    set_left_plan(p, lt);
    let rt = rank_walk(p.righttree(), false, par)?;
    set_right_plan(p, rt);
    if let Some(sq) = p.cast::<sys::SubqueryScan>() {
        let sub = rank_walk(sq.subplan(), below, par)?;
        set_subquery_plan(sq, sub);
    } else if let Some(ap) = p.cast::<sys::Append>() {
        rank_walk_list(ap.appendplans(), par)?;
    } else if let Some(ma) = p.cast::<sys::MergeAppend>() {
        rank_walk_list(ma.mergeplans(), par)?;
    } else if let Some(cs) = p.cast::<sys::CustomScan>() {
        rank_walk_list(cs.custom_plans(), par)?;
    } else if let Some(sort) = p.cast::<sys::Sort>()
        && let Some(child) = lt
        && rank_sort_ok(sort, child, bound, par)?
    {
        let mut node = ptr::null_mut();
        planner::call_host(|e| unsafe { planner::sift_pg_plan_make_node(p.as_ptr().cast(), &raw mut node, e) })?;
        return Ok(unsafe { PgRef::from_raw(node.cast()) });
    }
    Ok(Some(p))
}
pub unsafe extern "C" fn sift_agg_rank_sorts(stmt: *mut c_void) {
    pg_call(|| {
        let Some(stmt) = (unsafe { PgRef::<sys::PlannedStmt>::from_raw(stmt.cast()) }) else {
            return Ok(());
        };
        let top = rank_walk(stmt.plan_tree(), false, false)?;
        set_plan_tree(stmt, top);
        let subs = stmt.subplans();
        let par_needed = stmt.parallel_mode_needed();
        for (i, item) in subs.iter().enumerate() {
            let Some(item) = item else { continue };
            let Some(sp) = item.cast::<sys::Plan>() else { continue };
            let par = par_needed && sp.parallel_safe();
            if let Some(nsp) = rank_walk(Some(sp), false, par)?
                && nsp.as_ptr() != sp.as_ptr()
            {
                set_list_item(subs, i, Some(nsp.node()));
            }
        }
        Ok(())
    });
}
