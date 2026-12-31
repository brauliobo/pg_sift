use crate::hooks::sift_f2d_granule_rows;
use crate::plan::abi::star::{SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SIFT_STAR_MAX_PAY, SSC_STR};
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::support::pg_call;
use crate::plan::bridge::support::{
    agg_plan_fields, cpu_operator_cost, index_key_at, max_align_f64, prunes_partitions_at_start, seq_page_cost,
    set_left_plan, set_list_item, set_plan_tree, set_right_plan, set_subquery_plan, sift_agg_rel_card_view,
    sift_star_chunks, sift_star_parts_split, sift_store_ops_for_oid, spec_part_source,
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
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg as pg_sys;
/* ---- 2. Partitioned Scan Pricing ---- */
fn leaves_alike(p: *const sift_abi::PgNode, part_leaves: *const PgList) -> Result<bool, SiftError> {
    let lead = unsafe { list_iter_ptr::<sift_abi::PgNode>(part_leaves.cast()) }.next().unwrap_or(ptr::null_mut());
    let m0 = spec_part_source(p, lead, 0);
    let oid0 = (m0 >> 32) as u32;
    let tbl0 = (m0 & 1) != 0;
    let nc0 = ((m0 >> 8) & 0xff) as i32;
    let nkc0 = ((m0 >> 16) & 0xff) as i32;
    let ops0 = unsafe { sift_store_ops_for_oid(oid0, tbl0) };
    for (k, leaf) in unsafe { list_iter_ptr::<sift_abi::PgNode>(part_leaves.cast()) }.enumerate() {
        let mk = spec_part_source(p, leaf, k as i64);
        let oid = (mk >> 32) as u32;
        let tbl = (mk & 1) != 0;
        if unsafe { sift_store_ops_for_oid(oid, tbl) } != ops0 || tbl != tbl0 {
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
                planner::sift_pg_plan_agg_top_attno_of(p.cast_mut(), rel, &raw mut att, e)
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
    p: *const sift_abi::PgNode,
    leaf: *mut sift_abi::PgNode,
    k: c_int,
    kind: c_int,
    groups: f64,
    out: &mut SiftRsPartLeafPrice,
) -> Result<(), SiftError> {
    planner::call_host(|e| unsafe {
        planner::sift_pg_plan_agg_spec_of_source(
            p.cast_mut(),
            leaf,
            ptr::from_mut(out).cast(),
            i64::from(k),
            i64::from(kind),
            groups.to_bits(),
            e,
        )
    })
}
fn sum_leaves_rs(p: *const sift_abi::PgNode, kind: c_int, groups: f64) -> Result<(f64, f64, f64), SiftError> {
    let mut pi = [ptr::null_mut::<PgList>(); 16];
    let _ = agg_plan_fields(p, pi.as_mut_ptr().cast());
    let part_leaves = pi[3].cast_const();
    let leaf_iter = unsafe { list_iter_ptr::<sift_abi::PgNode>(part_leaves.cast()) };
    let n = leaf_iter.len() as c_int;
    let alike = n > 8 && leaves_alike(p, part_leaves)?;
    let start_prune = prunes_partitions_at_start(p) != 0;
    let prune_share = if start_prune {
        let mut bits = 0;
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_agg_part_prune_start_share(p.cast_mut(), i64::from(n), &raw mut bits, e)
        })?;
        f64::from_bits(bits)
    } else {
        1.0
    };
    let mut leaves = vec![SiftRsPartLeafPrice::default(); leaf_iter.len()];
    if alike {
        let (mut min_i, mut max_i, med_i) = (0usize, 0usize, leaf_iter.len() / 2);
        let (mut min_l, mut max_l, mut med_l) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let (mut min_t, mut max_t) = (-1.0f64, -1.0f64);
        for (k, leaf) in leaf_iter.enumerate() {
            let t = unsafe { PgRef::<pg_sys::RelOptInfo>::from_raw(leaf.cast()) }.map_or(0.0, |r| r.tuples()).max(0.0);
            leaves[k].tuples = t;
            if k == 0 || t < min_t {
                min_t = t;
                min_i = k;
                min_l = leaf;
            }
            if k == 0 || t > max_t {
                max_t = t;
                max_i = k;
                max_l = leaf;
            }
            if k == med_i {
                med_l = leaf;
            }
        }
        price_leaf_one(p, min_l, min_i as c_int, kind, groups, &mut leaves[min_i])?;
        if med_i != min_i && med_i != max_i {
            price_leaf_one(p, med_l, med_i as c_int, kind, groups, &mut leaves[med_i])?;
        }
        if max_i != min_i {
            price_leaf_one(p, max_l, max_i as c_int, kind, groups, &mut leaves[max_i])?;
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
        for (k, (leaf, slot)) in leaf_iter.zip(leaves.iter_mut()).enumerate() {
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
pub(crate) fn partition_rows_cost(p: *const sift_abi::PgNode) -> Result<(f64, f64), SiftError> {
    let (_, price, rows) = sum_leaves_rs(p, 2, 0.0)?;
    Ok((rows, price))
}
pub unsafe extern "C" fn sift_agg_plan_bound_scan(p: *mut c_void) -> *const c_void {
    let mut pi = [ptr::null_mut::<sift_abi::PgNode>(); 16];
    let _ = agg_plan_fields(p.cast_const().cast(), pi.as_mut_ptr().cast());
    if !pi[5].is_null() || pi[2].is_null() || !pi[3].is_null() {
        return ptr::null();
    }
    if !pi[4].is_null() {
        return pi[4].cast_const().cast();
    }
    let mut out = ptr::null();
    pg_call(|| {
        let mut out_p = ptr::null_mut();
        planner::call_host(|e| unsafe { planner::sift_pg_plan_agg_agg_price(p.cast(), &raw mut out_p, 1, e) })?;
        out = out_p;
        Ok(())
    });
    out.cast()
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
pub(crate) fn plan_rows_scan_price(p: *const c_void, join_rows: f64) -> Result<f64, SiftError> {
    let mut pi = [0u64; 16];
    let _ = agg_plan_fields(p.cast(), pi.as_mut_ptr().cast());
    let (open, scan);

    if pi[3] != 0 {
        (open, scan, _) = sum_leaves_rs(p.cast(), 1, 0.0)?;
    } else {
        (open, scan) = planner::agg_rows_source_scan_price(p as *mut sift_abi::PgNode, 0, 0)?;
    }
    let share = unsafe { sift_agg_plan_read_share(p, join_rows) };
    Ok(open + (scan - open) * share)
}
pub(crate) fn plan_scan_cost_impl(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    groups: f64,
    startup: *mut f64,
    total: *mut f64,
) -> Result<(), SiftError> {
    unsafe {
        let mut pi = [0u64; 16];
        let _ = agg_plan_fields(p.cast_const().cast(), pi.as_mut_ptr().cast());
        let (open, mut scan) = if pi[3] != 0 {
            let (open, scan, _) = sum_leaves_rs(p.cast_const().cast(), 0, groups)?;
            (open, scan)
        } else {
            planner::agg_rows_source_scan_price(p.cast(), groups.to_bits(), 1)?
        };
        if pi[7] != 0 {
            let (mut touch_b, mut tc_b) = (0, 0);
            planner::call_host(|e| planner::sift_pg_plan_agg_text_cost(p.cast(), &raw mut touch_b, &raw mut tc_b, e))?;
            let touch = f64::from_bits(touch_b);
            let tc = f64::from_bits(tc_b);
            scan = (scan * touch + tc).max(open);
        }
        (*startup, *total) = (open, scan);
        Ok(())
    }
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
    ptypes: *const u32,
    npay: c_int,
    rows: f64,
    width: f64,
    span: f64,
    budget: u64,
) -> f64 {
    unsafe {
        let mut sh: CSiftStarShape = FromZeros::new_zeroed();
        sh.mode = mode;
        sh.nkeys = 1;
        sh.npay = npay;
        sh.budget = budget;
        sh.lo_inc = true;
        sh.hi_inc = true;
        sh.kcls[0] = sift_star_cls_of_type(ktype);
        for (c, &pt) in opt_slice(ptypes, npay.max(0) as usize).iter().enumerate() {
            sh.pcls[c] = sift_star_cls_of_type(pt);
            sh.pwidth[c] = sift_star_int_width(pt);
        }
        let strs = star_str_bytes(&sh, width);
        sift_star_dense_est(&sh, rows, span, strs)
    }
}
fn star_dim_bytes_and_reads(
    x: *const CSiftAggExt,
    d: c_int,
    rows: f64,
    width: f64,
) -> Result<(f64, f64, f64), SiftError> {
    unsafe {
        let ext = &*x;
        let (ndims, span) = (ext.ndims, ext.dim[d as usize].span);
        let budget = sift_agg_star_budget(ndims);
        let mut max_u = 0;
        planner::call_host(|e| planner::sift_pg_plan_limit(&raw mut max_u, e))?;
        let maxparts = max_u as f64;
        let mut sh: CSiftStarShape = FromZeros::new_zeroed();
        sift_star_shape_of(x, d, budget, &mut sh);
        let strs = star_str_bytes(&sh, width);
        let mut bytes = if span > 0.0 { sift_star_dense_est(&sh, rows, span, strs) } else { -1.0 };
        if bytes < 0.0 {
            bytes = sift_star_table_est(&sh, rows, strs);
        }
        let mut passes = 1.0f64;
        if bytes > budget as f64 {
            if !sift_star_parts_split(&sh) {
                passes = if sift_star_chunks(sh.mode, sh.on) { (bytes / budget as f64).ceil() } else { 1.0 };
            } else {
                passes = core::iter::successors(Some(2.0f64), |&p| {
                    (p < maxparts && sift_star_table_est(&sh, rows / p, strs) > (budget as f64) / 2.0)
                        .then_some(p * 2.0)
                })
                .last()
                .unwrap_or(2.0);
            }
        }
        Ok((1.0, passes, bytes))
    }
}
pub unsafe fn sift_agg_star_reads(x: *const CSiftAggExt, d: c_int, rows: f64, width: f64, passes: *mut f64) -> f64 {
    let mut reads = 1.0f64;
    pg_call(|| {
        let (r, pa, _) = star_dim_bytes_and_reads(x, d, rows, width)?;
        reads = r;
        unsafe { *passes = pa };
        Ok(())
    });
    reads
}
pub(crate) fn star_pass_cost_impl(
    x: *const CSiftAggExt,
    children: *mut PgList,
    scan: f64,
    passes: *mut f64,
) -> Result<f64, SiftError> {
    let child_iter = unsafe { list_iter_ptr::<sift_abi::PgNode>(children.cast()) };
    let n = child_iter.len();
    let mut dims = [SiftRsStarDimPassIn { reads: 0.0, parts: 0.0, bytes: 0.0, reread_cost: 0.0 }; SIFT_STAR_MAX_DIMS];
    for (d, (slot, child)) in dims.iter_mut().zip(child_iter).enumerate() {
        let path = unsafe { PgRef::<pg_sys::Path>::from_raw(child.cast()) };
        let (rows, width) = path.map_or((0.0, 0), |p| (p.rows(), p.pathtarget().map_or(0, PgRef::width)));
        let (reads, parts, bytes) = star_dim_bytes_and_reads(x, d as i32, rows, f64::from(width))?;
        let mut reread_bits = 0;
        planner::call_host(|e| unsafe { planner::sift_pg_plan_strip_disable_cost(child, &raw mut reread_bits, e) })?;
        *slot = SiftRsStarDimPassIn { reads, parts, bytes, reread_cost: f64::from_bits(reread_bits) };
    }
    let seq_cost = seq_page_cost();
    let mut cost = 0.0f64;
    if unsafe { sift_rs_star_pass_cost(dims.as_ptr(), n as u32, scan, seq_cost, passes, &mut cost) } {
        Ok(cost)
    } else {
        Ok(-1.0)
    }
}
/* ---- 4. Rank Sort Plan Rewriter ---- */
fn rank_sort_ok(
    sort: PgRef<'_, pg_sys::Sort>,
    child: PgRef<'_, pg_sys::Plan>,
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
fn rank_walk_list(plans: PgListRef<'_, pg_sys::Node>, parallel: bool) -> Result<(), SiftError> {
    for (i, item) in plans.iter().enumerate() {
        let np = rank_walk(item.and_then(PgRef::cast::<pg_sys::Plan>), false, parallel)?;
        set_list_item(plans, i, np.map(PgRef::node));
    }
    Ok(())
}
const T_GATHER_MERGE: pg_sys::NodeTag = pg_sys::NodeTag(pg_sys::NodeTag::T_Gather.0 + 1);
const _: () = assert!(pg_sys::NodeTag::T_Gather.0 + 2 == pg_sys::NodeTag::T_Hash.0);

fn rank_walk<'a>(
    plan: Option<PgRef<'a, pg_sys::Plan>>,
    bound: bool,
    parallel: bool,
) -> Result<Option<PgRef<'a, pg_sys::Plan>>, SiftError> {
    let Some(p) = plan else {
        return Ok(None);
    };
    let tag = p.tag();
    let is_par = matches!(tag, pg_sys::NodeTag::T_Gather | T_GATHER_MERGE);
    let below = tag == pg_sys::NodeTag::T_Limit
        || (bound
            && matches!(
                tag,
                pg_sys::NodeTag::T_SubqueryScan
                    | pg_sys::NodeTag::T_Result
                    | pg_sys::NodeTag::T_Gather
                    | T_GATHER_MERGE
            ));
    let par = parallel || is_par;
    let lt = rank_walk(p.lefttree(), below, par)?;
    set_left_plan(p, lt);
    let rt = rank_walk(p.righttree(), false, par)?;
    set_right_plan(p, rt);
    if let Some(sq) = p.cast::<pg_sys::SubqueryScan>() {
        let sub = rank_walk(sq.subplan(), below, par)?;
        set_subquery_plan(sq, sub);
    } else if let Some(ap) = p.cast::<pg_sys::Append>() {
        rank_walk_list(ap.appendplans(), par)?;
    } else if let Some(ma) = p.cast::<pg_sys::MergeAppend>() {
        rank_walk_list(ma.mergeplans(), par)?;
    } else if let Some(cs) = p.cast::<pg_sys::CustomScan>() {
        rank_walk_list(cs.custom_plans(), par)?;
    } else if let Some(sort) = p.cast::<pg_sys::Sort>()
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
        let Some(stmt) = (unsafe { PgRef::<pg_sys::PlannedStmt>::from_raw(stmt.cast()) }) else {
            return Ok(());
        };
        let top = rank_walk(stmt.plan_tree(), false, false)?;
        set_plan_tree(stmt, top);
        let subs = stmt.subplans();
        let par_needed = stmt.parallel_mode_needed();
        for (i, item) in subs.iter().enumerate() {
            let sp = item.and_then(PgRef::cast::<pg_sys::Plan>);
            let par = par_needed && sp.is_some_and(|p| p.parallel_safe());
            let nsp = rank_walk(sp, false, par)?;
            set_list_item(subs, i, nsp.map(PgRef::node));
        }
        Ok(())
    });
}
