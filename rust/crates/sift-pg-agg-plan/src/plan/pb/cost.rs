//! Replaces `src/host_pg/plan_bridge_cost.c` (sections 1-4):
//! hash-group spill cost, preagg answered share, lookup-key guesses,
//! key-share & stat-span helpers, and cardinality group estimates.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;

use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use core::slice;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};

use crate::plan::cost::pricing::{sift_rs_f6_lookup_keys_guess, sift_rs_f6_lookups_guess};
use sift_cost::card_stats::{card_ndv, card_ndv_multi};
use sift_cost::group_spill_cost_exact;
use sift_host::SiftError;
use sift_plan_ir::PgCostParams;

use crate::plan::cost::model::{SiftCardStatsView, SiftColCardStats};
use sift_pg_agg_abi::agg::CSiftAggSpec;

use super::card_groups::card_groups_rs;
use super::core_bridge::snapshot_cost_params;
use super::cost_scan::key_pg_ndv_rs;
use super::{
    PB_TAG_SAOP as TAG_SAOP, bms_is_member, bms_next_member, list_len, list_nth, node_tag,
    pg_expr_mut, pg_lappend, pg_list_free, pg_list_make1,
};
use crate::plan::consts::{TAG_CONST, TAG_FUNCEXPR, TAG_OPEXPR, TAG_VAR};

use crate::plan::consts::{
    RELOPT_BASEREL, RELOPT_JOINREL, RTE_CTE, RTE_FUNCTION, RTE_RELATION_WORD as RTE_RELATION,
    RTE_SUBQUERY_WORD as RTE_SUBQUERY, RTE_VALUES, SIFT_CSTAT_HAS_NDV,
};
const STATS_EXT_NDISTINCT: u64 = b'd' as u64;

pub fn card_leaf_value_rs(typid: u32, raw_i64: i64) -> Option<i64> {
    match typid {
        INT2OID | INT4OID | DATEOID | INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => Some(raw_i64),
        _ => None,
    }
}

pub(super) fn leaf_stats(
    view: &SiftCardStatsView,
    leaf: i32,
) -> Result<Option<&SiftColCardStats>, SiftError> {
    let col = crate::plan::host::inlines::sift_card_col(ptr::from_ref(view).cast(), leaf as u64)?;
    Ok(unsafe { col.cast::<SiftColCardStats>().as_ref() })
}

pub fn card_leaf_rs(ix: *const sift_abi::HostIndexOptInfo, col: i32) -> Result<i32, SiftError> {
    let ii = query::index_info(ix.cast_mut().cast());
    let ca = backend::sift_range::index_paths::cardinality_leaf(col as i64, ii.oid)?;
    Ok(ca as i32)
}

pub fn card_ndistinct_stats_rs(rel: *const sift_abi::HostRelOptInfo) -> bool {
    let rli = query::rel_lists(rel.cast_mut().cast());
    let statlist = rli.stats;
    for i in 0..list_len(statlist) {
        if query::node_fields::stats_kind(list_nth(statlist, i)) == STATS_EXT_NDISTINCT {
            return true;
        }
    }
    false
}

pub fn card_mixed_groups_rs(
    root: *mut sift_abi::HostPlannerInfo,
    group_exprs: *const sift_abi::PgList,
    d: &mut [f64],
    rows: f64,
) -> Result<f64, SiftError> {
    for (i, slot) in d.iter_mut().enumerate() {
        if *slot < 0.0 {
            let one = pg_list_make1(list_nth(group_exprs.cast(), i as i32))?;
            let res = pg_leaf::estimate_groups(root.cast(), one, rows);
            let _ = pg_list_free(one.cast());
            let eg = res?;
            *slot = eg;
        }
    }
    let eg = pg_leaf::estimate_groups(root.cast(), group_exprs.cast_mut().cast(), rows)?;
    Ok(card_ndv_multi(d, rows, 0.0).min(eg))
}

pub fn card_group_estimate_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    group_exprs: *mut sift_abi::PgList,
    rows: f64,
) -> Result<f64, SiftError> {
    let view: *const SiftCardStatsView = if ix.is_null() {
        ptr::null()
    } else {
        let ii = query::index_info(ix.cast_mut().cast());
        if (ii.flags & 1) != 0 {
            ptr::null()
        } else {
            let va = backend::sift_range::relation_cardinality(ii.oid, 0)?;
            va.cast()
        }
    };
    let groups = card_groups_rs(root, rel, ix, view, group_exprs, rows.max(1.0))?;
    if groups >= 1.0 {
        return Ok(groups);
    }
    let eg = pg_leaf::estimate_groups(root.cast(), group_exprs.cast(), rows)?;
    Ok(eg)
}

// ============================================================================
// 1. Hash-Group Spill Cost
// ============================================================================

pub fn group_spill_cost_rs(
    spec: *const c_void,
    groups: f64,
    rows: f64,
    need_bytes_out: *mut f64,
) -> Result<f64, SiftError> {
    let p = PgCostParams::from(snapshot_cost_params());
    let sp = backend::sift_range::index_paths::cost_settings(spec.cast_mut())?;
    let nkeys = sp.keys as i32;
    let naggs = sp.aggregates as i32;
    let slot64_bytes = sp.slot64_bytes as usize;
    let acc_bytes = sp.acc_bytes as usize;
    let relid = sp.relid as u32;
    let is_table = (sp.is_table & 1) != 0;
    let budget = sp.hash_limit;

    let mut eff = groups;
    if nkeys > 1 && relid != 0 {
        let va = backend::sift_range::relation_cardinality(relid as u64, u64::from(is_table))?;
        let view = va.cast::<SiftCardStatsView>();
        let total = if let Some(sv) = unsafe { view.as_ref() } {
            (sv.total_live_rows as f64).max(1.0)
        } else {
            rows.max(1.0)
        };
        let mut ndvs = Vec::with_capacity(nkeys as usize);
        let mut all_ok = true;
        let sp_ref = unsafe { &*spec.cast::<CSiftAggSpec>() };
        for &k in unsafe { sift_pg_base::guard::opt_slice(sp_ref.key, nkeys.max(0) as usize) } {
            if k.src != 0 || k.derive != 0 || (k.attno <= 0 && k.jleaf <= 0) {
                all_ok = false;
                break;
            }
            let is_col = k.attno > 0;
            let attno = k.attno;
            let jleaf = k.jleaf;
            let leaf = if view.is_null() {
                -1
            } else if jleaf > 0 {
                jleaf - 1
            } else if is_col {
                if is_table {
                    attno - 1
                } else {
                    let cl = backend::sift_range::index_paths::cardinality_leaf(
                        (attno - 1) as i64,
                        relid as u64,
                    )?;
                    cl as i32
                }
            } else {
                -1
            };
            let mut ndv = 0.0;
            if leaf >= 0
                && let Some(sv) = unsafe { view.as_ref() }
                && let Some(cs) = leaf_stats(sv, leaf)?
                && (cs.flags & SIFT_CSTAT_HAS_NDV) != 0
                && cs.ndv_est > 0.0
            {
                ndv = card_ndv(cs.ndv_est, total, rows.max(1.0));
            }
            if ndv <= 0.0 && is_col && jleaf == 0 {
                ndv = key_pg_ndv_rs(relid, is_table, attno, rows.max(1.0))?;
            }
            if ndv <= 0.0 {
                all_ok = false;
                break;
            }
            ndvs.push(ndv);
        }
        if all_ok {
            eff = eff.min(card_ndv_multi(&ndvs, rows.max(1.0), 0.0));
        }
    }
    let (cost, need) =
        group_spill_cost_exact(nkeys, naggs, slot64_bytes, acc_bytes, eff, rows, budget, &p);
    // SAFETY: caller guarantees `need_bytes_out` is writable when non-null.
    unsafe { sift_pg_base::guard::write_opt(need_bytes_out, need) };
    Ok(cost)
}

// ============================================================================
// 2. Preagg Answered Share
// ============================================================================

fn probe_qual_mut(node: *mut c_void, relid: u32) -> Result<*mut c_void, SiftError> {
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    let tag = node_tag(node);
    if tag == TAG_VAR {
        let vi = query::var_info(node);
        if vi.varno as u32 == relid && vi.levelsup == 0 {
            let b = backend::core_ops::copy_base_var(node)?;
            return Ok(b);
        }
    }
    if tag == crate::plan::consts::TAG_PARAM {
        let b = backend::core_ops::parameter_value(node)?;
        return Ok(b);
    }
    pg_expr_mut(node, &mut |child| probe_qual_mut(child, relid))
}

pub fn preagg_answered_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    spec: *const c_void,
) -> Result<f64, SiftError> {
    let ca = backend::sift_range::index_paths::can_use_index(
        root.cast(),
        rel.cast_mut(),
        ix.cast_mut(),
        spec.cast_mut(),
    )?;
    if ca == 0 {
        return Ok(0.0);
    }
    let ri = query::rel_info(rel.cast_mut().cast());
    let relid = ri.relid as u32;
    let rli = query::rel_lists(rel.cast_mut().cast());
    let mut quals: *mut c_void = ptr::null_mut();
    for i in 0..list_len(rli.restrictions.cast()) {
        let rii = query::restrict_info(list_nth(rli.restrictions.cast(), i));
        quals = pg_lappend(quals, probe_qual_mut(rii.clause, relid)?)?;
    }
    let ans = backend::sift_range::index_paths::index_selectivity(
        ix.cast_mut(),
        spec.cast_mut(),
        quals.cast(),
    )?;
    Ok(ans)
}

// ============================================================================
// 3. Lookup Key-Count Guesses & CTE Root
// ============================================================================

pub fn cte_root_rs(root: *mut sift_abi::HostPlannerInfo, rte: *mut c_void) -> *mut c_void {
    let rti = query::rte_info(rte);
    let levelsup = rti.levelsup;
    let ctename_p = rti.cte_name.cast::<c_char>();
    let mut owner = root;
    for _ in 0..levelsup {
        if owner.is_null() {
            return ptr::null_mut();
        }
        let pi = query::planner_info(owner);
        owner = pi.parent_root.cast();
    }
    if owner.is_null() || ctename_p.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `ctename_p` is NUL-terminated.
    let target = unsafe { CStr::from_ptr(ctename_p) }.to_bytes();
    let pi = query::planner_info(owner);
    let ql = query::query_lists(pi.parse);
    let ctes = ql.ctes;
    for ndx in 0..list_len(ctes) {
        let cte = list_nth(ctes, ndx);
        let ci = query::node_fields::cte(cte);
        let nm = ci.name.cast::<c_char>();
        if !nm.is_null() && unsafe { CStr::from_ptr(nm) }.to_bytes() == target {
            if ci.recursive != 0 {
                return ptr::null_mut();
            }
            let sr = query::node_fields::subroot(root.cast(), owner.cast(), ndx as i64);
            return sr;
        }
    }
    ptr::null_mut()
}

fn filter_counted(
    root: *mut sift_abi::HostPlannerInfo,
    ri: *const c_void,
) -> Result<bool, SiftError> {
    let rii = query::restrict_info(ri.cast_mut());
    let cl = rii.clause;
    let tag = node_tag(cl);
    if tag != TAG_OPEXPR && tag != TAG_SAOP {
        return Ok(true);
    }
    let oi = query::tail::op_func_info(cl);
    let args = oi.args;
    if list_len(args) != 2 {
        return Ok(true);
    }
    let sa = pg_leaf::restriction_stats(root.cast(), args, 0)?;
    if sa.found == 0 {
        return Ok((pg_leaf::ast_has_vars(list_nth(args, 0))? != 0)
            && (pg_leaf::ast_has_vars(list_nth(args, 1))? != 0));
    }
    Ok(sa.has_stats != 0)
}

fn lookup_counted(
    root: *mut sift_abi::HostPlannerInfo,
    lookup: *const sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    let ri = query::rel_info(lookup.cast_mut().cast());
    if ri.kind == RELOPT_JOINREL {
        let mut all = true;
        let mut r = -1;
        loop {
            r = bms_next_member(ri.relids, r);
            if r < 0 {
                break;
            }
            let pr = query::planner_rel(root, r as i64);
            if !pr.is_null() {
                all &= lookup_counted(root, pr)?;
            }
        }
        return Ok(all);
    }
    let rta = query::planner_rt(root, ri.relid);
    let rti = query::rte_info(rta);
    if rti.kind == RTE_VALUES {
        return Ok(true);
    }
    if rti.kind == RTE_FUNCTION && list_len(rti.functions) == 1 {
        let mi = query::node_fields::range_function(list_nth(rti.functions, 0));
        if node_tag(mi) == TAG_FUNCEXPR {
            let fi = query::tail::op_func_info(mi);
            for i in 0..list_len(fi.args) {
                if node_tag(list_nth(fi.args, i)) != TAG_CONST {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
    }
    if rti.kind != RTE_RELATION {
        return Ok(false);
    }
    let rli = query::rel_lists(lookup.cast_mut().cast());
    for i in 0..list_len(rli.restrictions.cast()) {
        if !filter_counted(root, list_nth(rli.restrictions.cast(), i))? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn scan_filtered_bases(p: *const c_void, relids: *const sift_abi::PgBitmapset) -> (bool, f64) {
    let pi = query::planner_info(p.cast_mut().cast());
    let size = pi.array_size as i32;
    let (mut nrel, mut nfilt) = (0, 0);
    let mut min_rows = 0.0f64;
    for r in 1..size {
        if !relids.is_null() && !bms_is_member(r, relids) {
            continue;
        }
        let pr = query::planner_rel(p.cast_mut().cast(), r as i64);
        if pr.is_null() {
            continue;
        }
        let ri = query::rel_info(pr.cast());
        if ri.kind != RELOPT_BASEREL {
            continue;
        }
        let rli = query::rel_lists(pr.cast());
        nrel += 1;
        if !rli.restrictions.is_null() {
            nfilt += 1;
        }
        let rmax = ri.rows.max(1.0);
        min_rows = if nrel == 1 { rmax } else { min_rows.min(rmax) };
    }
    let is_corr = nrel >= 2 && nfilt >= 2;
    (is_corr, if is_corr { min_rows } else { 0.0 })
}

pub(super) fn relation_subroot(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRelOptInfo,
    relid: u64,
) -> *mut sift_abi::HostPlannerInfo {
    let rte = query::planner_rt(root, relid);
    match query::rte_info(rte).kind {
        RTE_SUBQUERY => query::rel_lists(rel.cast_mut().cast()).subroot.cast(),
        RTE_CTE => cte_root_rs(root, rte).cast(),
        _ => ptr::null_mut(),
    }
}

fn correlated_join_cap(
    root: *mut sift_abi::HostPlannerInfo,
    lookup: *const sift_abi::HostRelOptInfo,
) -> (bool, f64) {
    let ri = query::rel_info(lookup.cast_mut().cast());
    if ri.kind == RELOPT_JOINREL {
        return scan_filtered_bases(root.cast(), ri.relids);
    }
    if ri.kind == RELOPT_BASEREL {
        let sub = relation_subroot(root, lookup, ri.relid);
        if !sub.is_null() {
            let spi = query::planner_info(sub);
            let ql = query::query_lists(spi.parse);
            if ql.set_operations.is_null() {
                return scan_filtered_bases(sub.cast(), ptr::null());
            }
        }
    }
    (false, 0.0)
}

pub fn lookup_keys_guess_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    att: i16,
    lookup: *const sift_abi::HostRelOptInfo,
) -> Result<f64, SiftError> {
    let (is_corr, corr_cap) = correlated_join_cap(root, lookup);
    let counted = lookup_counted(root, lookup)?;
    let lri = query::rel_info(lookup.cast_mut().cast());
    let lrows = lri.rows;
    let rows = lrows.max(1.0);
    let (mut has_stat, mut isdefault, mut nd) = (false, true, 0.0);
    if (is_corr && corr_cap > rows) || !counted {
        let ri = query::rel_info(rel.cast());
        let var = pg_leaf::make_var(ri.relid, att as i64, 0, 0, 0, 0)?;
        let stats = pg_leaf::variable_stats(root.cast(), var, 0, 0.0)?;
        nd = stats.distinct_count;
        isdefault = stats.default_estimate != 0;
        has_stat = true;
    }
    Ok(sift_rs_f6_lookup_keys_guess(
        has_stat, isdefault, nd, lrows, counted, is_corr, corr_cap,
    ))
}

pub fn lookups_guess_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    atts: *const i16,
    lookups: *const *mut sift_abi::HostRelOptInfo,
    n: usize,
    input_rows: f64,
) -> Result<f64, SiftError> {
    // SAFETY: caller provides `n` readable elements.
    let att_s = if n > 0 {
        unsafe { slice::from_raw_parts(atts, n) }
    } else {
        &[]
    };
    let mut g = Vec::with_capacity(n);
    for (d, &att) in att_s.iter().enumerate() {
        let lk = unsafe { *lookups.add(d) };
        g.push(if att > 0 {
            lookup_keys_guess_rs(root, rel, att, lk)?
        } else {
            1.0
        });
    }
    let ri = query::rel_info(rel.cast());
    Ok(unsafe {
        sift_rs_f6_lookups_guess(att_s.as_ptr(), g.as_ptr(), n as u32, ri.rows, input_rows)
    })
}
