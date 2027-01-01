use super::backend::query;
use super::card_groups::card_groups_rs;
use super::cost_scan::key_pg_ndv_rs;
use super::{
    PB_TAG_SAOP as TAG_SAOP, backend, bms_is_member, list_first, list_len, list_nth, node_tag, pg_expr_mut, pg_lappend,
    pg_list_free, pg_list_make1,
};
use crate::pg::{PlanIndexOpt, PlanRelOpt, PlanRootOpt};
use crate::plan::consts::{
    RELOPT_BASEREL, RELOPT_JOINREL, RTE_CTE, RTE_FUNCTION, RTE_RELATION_WORD as RTE_RELATION,
    RTE_SUBQUERY_WORD as RTE_SUBQUERY, RTE_VALUES, SIFT_CSTAT_HAS_NDV, TAG_CONST, TAG_FUNCEXPR, TAG_OPEXPR, TAG_VAR,
};
use crate::plan::cost::pricing::sift_rs_f6_lookups_guess;
use crate::plan::host::pg;
use crate::plan::pb::core::{CardStatsExt, CardStatsView, snapshot_cost_params};
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostIndexOptInfo, HostPlannerInfo, HostRelOptInfo, PgNode};
use sift_cost::card_stats::{card_ndv, card_ndv_multi};
use sift_cost::{group_spill_cost_exact, lookup_keys_guess};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg::Node;
use sift_plan_ir::{PgColStatIr, PgCostParams};
const STATS_EXT_NDISTINCT: u64 = b'd' as u64;
pub fn card_leaf_value_rs(typid: u32, raw_i64: i64) -> Option<i64> {
    match typid {
        INT2OID | INT4OID | DATEOID | INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => Some(raw_i64),
        _ => None,
    }
}
pub fn card_leaf_rs(ix: *const HostIndexOptInfo, col: i32) -> Result<i32, SiftError> {
    let ii = query::index_info(ix.cast());
    let ca = backend::sift_range::index_paths::cardinality_leaf(col as i64, ii.oid)?;
    Ok(ca as i32)
}
pub fn card_ndistinct_stats_rs(rel: PlanRelOpt<'_>) -> bool {
    let rli = query::rel_lists(rel.as_ptr().cast());
    let statlist = rli.stats;
    for item in crate::plan::host::client::list_ptrs((statlist).cast()) {
        if query::node_fields::stats_kind(item) == STATS_EXT_NDISTINCT {
            return true;
        }
    }
    false
}
pub fn card_mixed_groups_rs(
    root: PlanRootOpt<'_>,
    group_exprs: PgListRef<'_, Node>,
    d: &mut [f64],
    rows: f64,
) -> Result<f64, SiftError> {
    for (slot, expr) in d.iter_mut().zip(group_exprs.iter().flatten()) {
        if *slot < 0.0 {
            let one = pg_list_make1(expr.as_ptr().cast())?;
            let res = pg::estimate_groups(root.as_ptr().cast(), one, rows);
            let _ = pg_list_free(one.cast());
            let eg = res?;
            *slot = eg;
        }
    }
    let eg = pg::estimate_groups(root.as_ptr().cast(), group_exprs.as_ptr().cast(), rows)?;
    Ok(card_ndv_multi(d, rows, 0.0).min(eg))
}
pub fn card_group_estimate_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    group_exprs: *mut sift_abi::PgList,
    rows: f64,
) -> Result<f64, SiftError> {
    let view = super::price::index_view(ix.as_ptr())?;
    let groups =
        card_groups_rs(root, rel, ix, view, unsafe { PgListRef::from_raw(group_exprs.cast()) }, rows.max(1.0))?;
    if groups >= 1.0 {
        return Ok(groups);
    }
    pg::estimate_groups(root.as_ptr().cast(), group_exprs.cast(), rows)
}
pub fn group_spill_cost_rs(
    spec: *const sift_abi::handles::SiftAggSpec,
    groups: f64,
    rows: f64,
    need_bytes_out: *mut f64,
) -> Result<f64, SiftError> {
    unsafe {
        let p = PgCostParams::from(snapshot_cost_params());
        let sp = backend::sift_range::index_paths::cost_settings(PgRef::from_raw(spec as *mut PgNode))?;
        let (nkeys, naggs) = (sp.keys as i32, sp.aggregates as i32);
        let (slot64_bytes, acc_bytes) = (sp.slot64_bytes as usize, sp.acc_bytes as usize);
        let relid = sp.relid as u32;
        let is_table = (sp.is_table & 1) != 0;
        let (budget, mut eff) = (sp.hash_limit, groups);
        if nkeys > 1 && relid != 0 {
            let va = backend::sift_range::relation_cardinality(relid as u64, u64::from(is_table))?;
            let view = CardStatsView::from_raw(va.cast());
            let total = view.map_or(rows.max(1.0), |sv| (sv.get().total_live_rows as f64).max(1.0));
            let mut ndvs = Vec::with_capacity(nkeys as usize);
            let mut all_ok = true;
            let sp_ref = &*spec.cast::<CSiftAggSpec>();
            for &k in &*sp_ref.keys {
                if k.src != 0 || k.derive != 0 || (k.attno <= 0 && k.jleaf <= 0) {
                    all_ok = false;
                    break;
                }
                let is_col = k.attno > 0;
                let (attno, jleaf) = (k.attno, k.jleaf);
                let leaf = if view.is_none() {
                    -1
                } else if jleaf > 0 {
                    jleaf - 1
                } else if is_col {
                    if is_table {
                        attno - 1
                    } else {
                        let cl = backend::sift_range::index_paths::cardinality_leaf((attno - 1) as i64, relid as u64)?;
                        cl as i32
                    }
                } else {
                    -1
                };
                let mut ndv = 0.0;
                if leaf >= 0
                    && let Some(sv) = view
                    && let Some(cs) = sv.leaf_stats(leaf)?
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
        let (cost, need) = group_spill_cost_exact(nkeys, naggs, slot64_bytes, acc_bytes, eff, rows, budget, &p);
        sift_pg_base::guard::write_opt(need_bytes_out, need);
        Ok(cost)
    }
}
fn probe_qual_mut(node: super::Expr<'_>, relid: u32) -> Result<super::Expr<'_>, SiftError> {
    let Some(n) = node else { return Ok(None) };
    let tag = node_tag(n.as_ptr().cast());
    let value = if tag == TAG_VAR && {
        let vi = query::var_info(n.as_ptr().cast());
        vi.varno as u32 == relid && vi.levelsup == 0
    } {
        backend::run::copy_base_var(crate::pg::opt_abi(node))?
    } else if tag == crate::plan::consts::TAG_PARAM {
        backend::run::parameter_value(crate::pg::opt_abi(node))?
    } else {
        return pg_expr_mut(node, &mut |child| probe_qual_mut(child, relid));
    };
    Ok(unsafe { PgRef::from_raw(value.cast()) })
}
pub fn preagg_answered_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    spec: *const sift_abi::handles::SiftAggSpec,
) -> Result<f64, SiftError> {
    let ca = backend::sift_range::index_paths::can_use_index(crate::pg::opt_abi(root), rel, ix, spec as *mut PgNode)?;
    if ca == 0 {
        return Ok(0.0);
    }
    let ri = query::rel_info(rel.as_ptr().cast());
    let relid = ri.relid as u32;
    let rli = query::rel_lists(rel.as_ptr().cast());
    let mut quals: *mut PgNode = ptr::null_mut();
    for item in crate::plan::host::client::list_ptrs((rli.restrictions).cast()) {
        let rii = query::restrict_info(item.cast());
        quals =
            pg_lappend(quals, probe_qual_mut(unsafe { PgRef::from_raw(rii.clause.cast()) }, relid)?.as_ptr().cast())?;
    }
    let ans = backend::sift_range::index_paths::index_selectivity(
        ix,
        unsafe { PgRef::from_raw(spec as *mut PgNode) },
        quals.cast(),
    )?;
    Ok(ans)
}
pub fn cte_root_rs(root: *mut HostPlannerInfo, rte: *mut PgNode) -> *mut HostPlannerInfo {
    unsafe {
        let rti = query::rte_info(rte.cast());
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
        let target = CStr::from_ptr(ctename_p).to_bytes();
        let pi = query::planner_info(owner);
        let ql = query::query_lists(pi.parse.cast());
        let ctes = ql.ctes;
        for (ndx, cte) in list_iter_ptr::<PgNode>(ctes.cast()).enumerate() {
            let ci = query::node_fields::cte(PgRef::from_raw(cte));
            let nm = ci.name.cast::<c_char>();
            if !nm.is_null() && CStr::from_ptr(nm).to_bytes() == target {
                if ci.recursive != 0 {
                    return ptr::null_mut();
                }
                return query::node_fields::subroot(root.cast(), owner.cast(), ndx as i64).cast();
            }
        }
        ptr::null_mut()
    }
}
fn filter_counted(root: PlanRootOpt<'_>, ri: *const PgNode) -> Result<bool, SiftError> {
    let rii = query::restrict_info(ri.cast());
    let cl = rii.clause;
    let tag = node_tag(cl);
    if tag != TAG_OPEXPR && tag != TAG_SAOP {
        return Ok(true);
    }
    let oi = query::tail::op_func_info(cl.cast());
    let args = oi.args;
    if list_len(args) != 2 {
        return Ok(true);
    }
    let sa = pg::restriction_stats(root.as_ptr().cast(), args.cast(), 0)?;
    if sa.found == 0 {
        return Ok((pg::ast_has_vars(list_first(args))? != 0) && (pg::ast_has_vars(list_nth(args, 1))? != 0));
    }
    Ok(sa.has_stats != 0)
}
fn lookup_counted(root: PlanRootOpt<'_>, lookup: *const HostRelOptInfo) -> Result<bool, SiftError> {
    let ri = query::rel_info(lookup.cast());
    if ri.kind == RELOPT_JOINREL {
        let mut all = true;
        for r in crate::plan::pb::bms_members((ri.relids).cast()) {
            let pr = query::planner_rel(root.as_ptr(), r as i64);
            if !pr.is_null() {
                all &= lookup_counted(root, pr)?;
            }
        }
        return Ok(all);
    }
    let rta = query::planner_rt(root.as_ptr(), ri.relid);
    let rti = query::rte_info(rta.cast());
    if rti.kind == RTE_VALUES {
        return Ok(true);
    }
    if rti.kind == RTE_FUNCTION && list_len(rti.functions.cast()) == 1 {
        let mi = query::node_fields::range_function(list_first(rti.functions.cast()));
        if node_tag(mi.cast()) == TAG_FUNCEXPR {
            let fi = query::tail::op_func_info(mi);
            for item in crate::plan::host::client::list_ptrs((fi.args).cast()) {
                if node_tag(item.cast()) != TAG_CONST {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
    }
    if rti.kind != RTE_RELATION {
        return Ok(false);
    }
    let rli = query::rel_lists(lookup.cast());
    for item in crate::plan::host::client::list_ptrs((rli.restrictions).cast()) {
        if !filter_counted(root, item)? {
            return Ok(false);
        }
    }
    Ok(true)
}
fn scan_filtered_bases(p: *const PgNode, relids: *const sift_abi::PgBitmapset) -> (bool, f64) {
    let pi = query::planner_info(p as *mut _);
    let size = pi.array_size as i32;
    let (mut nrel, mut nfilt) = (0, 0);
    let mut min_rows = 0.0f64;
    for r in 1..size {
        if !relids.is_null() && !bms_is_member(r, relids) {
            continue;
        }
        let pr = query::planner_rel(p as *mut _, r as i64);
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
pub(super) fn relation_subroot(root: PlanRootOpt<'_>, rel: PlanRelOpt<'_>, relid: u64) -> *mut HostPlannerInfo {
    let rte = query::planner_rt(root.as_ptr(), relid);
    match query::rte_info(rte.cast()).kind {
        RTE_SUBQUERY => query::rel_lists(rel.as_ptr().cast()).subroot.cast(),
        RTE_CTE => cte_root_rs(root.as_ptr(), rte).cast(),
        _ => ptr::null_mut(),
    }
}
fn correlated_join_cap(root: PlanRootOpt<'_>, lookup: PlanRelOpt<'_>) -> (bool, f64) {
    let ri = query::rel_info(lookup.as_ptr().cast());
    if ri.kind == RELOPT_JOINREL {
        return scan_filtered_bases(root.as_ptr().cast(), ri.relids);
    }
    if ri.kind == RELOPT_BASEREL {
        let sub = relation_subroot(root, lookup, ri.relid);
        if !sub.is_null() {
            let spi = query::planner_info(sub);
            let ql = query::query_lists(spi.parse.cast());
            if ql.set_operations.is_null() {
                return scan_filtered_bases(sub.cast(), ptr::null());
            }
        }
    }
    (false, 0.0)
}
pub fn lookup_keys_guess_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    att: i16,
    lookup: *const HostRelOptInfo,
) -> Result<f64, SiftError> {
    let (is_corr, corr_cap) = unsafe { correlated_join_cap(root, PgRef::from_raw(lookup)) };
    let counted = lookup_counted(root, lookup)?;
    let lri = query::rel_info(lookup.cast());
    let lrows = lri.rows;
    let rows = lrows.max(1.0);
    let mut stat = None;
    if (is_corr && corr_cap > rows) || !counted {
        let ri = query::rel_info(rel.as_ptr().cast());
        let var = pg::make_var(ri.relid, att as i64, 0, 0, 0, 0)?;
        let stats = pg::variable_stats(root.as_ptr().cast(), var, 0, 0.0)?;
        stat = Some(PgColStatIr {
            is_default: stats.default_estimate != 0,
            ndistinct: stats.distinct_count,
            ..PgColStatIr::default()
        });
    }
    Ok(lookup_keys_guess(stat.as_ref(), lrows, counted, is_corr.then_some(corr_cap)))
}
pub fn lookups_guess_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    atts: &[i16],
    lookups: &[*mut HostRelOptInfo],
    input_rows: f64,
) -> Result<f64, SiftError> {
    let n = atts.len().min(lookups.len());
    let mut g = Vec::with_capacity(n);
    for (&att, &lk) in atts[..n].iter().zip(&lookups[..n]) {
        g.push(if att > 0 { lookup_keys_guess_rs(root, rel, att, lk)? } else { 1.0 });
    }
    let ri = query::rel_info(rel.as_ptr().cast());
    Ok(sift_rs_f6_lookups_guess(&atts[..n], &g, n as u32, ri.rows, input_rows))
}
