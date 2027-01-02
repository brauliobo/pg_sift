use super::backend::query;
use super::card_groups::card_groups_rs;
use super::cost_scan::key_pg_ndv_rs;
use super::{RelOpt, backend, host_ref, pg_expr_mut, pg_lappend_ref, pg_list_free, pg_list_make1, sys_ref};
use crate::pg::{PlanIndexOpt, PlanRelOpt, PlanRootOpt};
use crate::plan::consts::{RELOPT_BASEREL, RELOPT_JOINREL, SIFT_CSTAT_HAS_NDV};
use crate::plan::cost::pricing::sift_rs_f6_lookups_guess;
use crate::plan::host::pg;
use crate::plan::pb::core::{CardStatsExt, snapshot_cost_params};
use core::ptr;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_cost::card_stats::{card_ndv, card_ndv_multi};
use sift_cost::{group_spill_cost_exact, lookup_keys_guess};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_base::pg::PgBox;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_sys::pg::{self as sys, Node, NodeTag, RTEKind};
use sift_plan_ir::{PgColStatIr, PgCostParams};
const STATS_EXT_NDISTINCT: u64 = b'd' as u64;
pub fn card_leaf_value_rs(typid: u32, raw_i64: i64) -> Option<i64> {
    match typid {
        INT2OID | INT4OID | DATEOID | INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => Some(raw_i64),
        _ => None,
    }
}
pub fn card_leaf_rs(ix: PlanIndexOpt<'_>, col: i32) -> Result<i32, SiftError> {
    let oid = sys_ref(ix).map_or(0, |index| index.indexoid());
    Ok(backend::sift_range::index_paths::cardinality_leaf(col as i64, oid.into())? as i32)
}
pub fn card_ndistinct_stats_rs(rel: PlanRelOpt<'_>) -> bool {
    let stats = sys_ref(rel).map_or(PgListRef::NIL, |rel| rel.statlist());
    stats.iter().any(|item| query::node_fields::stats_kind(item) == STATS_EXT_NDISTINCT)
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
            let freed = pg_list_free(crate::pg::planner_list(&one));
            let eg = res?;
            freed?;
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
    group_exprs: PgListRef<'_, Node>,
    rows: f64,
) -> Result<f64, SiftError> {
    let groups =
        super::price::with_index_view(ix, |view| card_groups_rs(root, rel, ix, view, group_exprs, rows.max(1.0)))?;
    if groups >= 1.0 {
        return Ok(groups);
    }
    pg::estimate_groups(root.as_ptr().cast(), group_exprs.as_ptr().cast(), rows)
}
pub fn group_spill_cost_rs(spec: &CSiftAggSpec, groups: f64, rows: f64) -> Result<(f64, f64), SiftError> {
    let p = PgCostParams::from(snapshot_cost_params());
    let sizes = crate::plan::host::snapshot::store_settings().slot_sizes;
    let (slot64_bytes, acc_bytes) = ((sizes & 0xffff) as usize, ((sizes >> 16) & 0xffff) as usize);
    let (nkeys, naggs) = (spec.keys.count(), spec.calls.count());
    let (relid, is_table) = (spec.relid, spec.is_table);
    let (budget, mut eff) = (pg::hash_limit()? as f64, groups);
    if nkeys > 1 && relid != 0 {
        crate::ile::util::with_card_view(relid, is_table, |view| {
            let total = view.map_or(rows.max(1.0), |sv| (sv.get().total_live_rows as f64).max(1.0));
            let mut ndvs = Vec::with_capacity(nkeys as usize);
            let mut all_ok = true;
            for &k in &*spec.keys {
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
            Ok(())
        })?;
    }
    Ok(group_spill_cost_exact(nkeys, naggs, slot64_bytes, acc_bytes, eff, rows, budget, &p))
}
fn probe_qual_mut(node: super::Expr<'_>, relid: u32) -> Result<super::Expr<'_>, SiftError> {
    let Some(n) = node else { return Ok(None) };
    let own_var = n.cast::<sys::Var>().filter(|var| var.varno() as u32 == relid && var.varlevelsup() == 0);
    if let Some(var) = own_var {
        let mut copy = PgBox::copy_of(var)?;
        copy.varno = 1;
        copy.varnosyn = 1;
        Ok(Some(copy.share().node()))
    } else if let Some(param) = n.cast::<sys::Param>() {
        backend::run::parameter_value(param)
    } else {
        pg_expr_mut(node, &mut |child| probe_qual_mut(child, relid))
    }
}
pub fn preagg_answered_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    spec: &CSiftAggSpec,
) -> Result<f64, SiftError> {
    let ca = backend::sift_range::index_paths::can_use_index(crate::pg::opt_abi(root), rel, ix, spec)?;
    if ca == 0 {
        return Ok(0.0);
    }
    let target = sys_ref(rel);
    let relid = target.map_or(0, |rel| rel.relid());
    let restrictions = target.map_or(PgListRef::NIL, |rel| rel.baserestrictinfo());
    let mut quals = PgListRef::NIL;
    for restriction in restrictions.of::<sys::RestrictInfo>() {
        quals = pg_lappend_ref(quals, probe_qual_mut(restriction.clause(), relid)?)?;
    }
    let ans = backend::sift_range::index_paths::index_selectivity(
        ix,
        unsafe { PgRef::from_raw(ptr::from_ref(spec).cast_mut().cast()) },
        quals,
    )?;
    Ok(ans)
}
pub fn cte_root_rs<'a>(root: PlanRootOpt<'a>, rte: Option<PgRef<'a, sys::RangeTblEntry>>) -> PlanRootOpt<'a> {
    let (rte, mut owner) = (rte?, sys_ref(root));
    for _ in 0..rte.ctelevelsup() {
        owner = owner?.parent_root();
    }
    let (owner, target) = (owner?, rte.ctename()?);
    let mut ctes = owner.parse()?.cte_list().iter().enumerate();
    let (index, cte) = ctes.find_map(|(index, cte)| {
        let cte = cte?.cast::<sys::CommonTableExpr>()?;
        (cte.ctename() == Some(target)).then_some((index, cte))
    })?;
    if cte.cterecursive() {
        return None;
    }
    query::node_fields::subroot(root, host_ref(Some(owner)), index)
}
fn filter_counted(root: PlanRootOpt<'_>, restriction: PgRef<'_, sys::RestrictInfo>) -> Result<bool, SiftError> {
    let args = match restriction.clause() {
        Some(clause) if clause.tag() == NodeTag::T_OpExpr => clause.cast::<sys::OpExpr>().map(|op| op.args()),
        Some(clause) => clause.cast::<sys::ScalarArrayOpExpr>().map(|op| op.args()),
        None => None,
    };
    let Some(args) = args.filter(|args| args.len() == 2) else {
        return Ok(true);
    };
    let sa = pg::restriction_stats(root.as_ptr().cast(), args.as_ptr().cast(), 0)?;
    if sa.found == 0 {
        let has_vars = |i| pg::ast_has_vars(args.get(i).as_ptr().cast()).map(|found| found != 0);
        return Ok(has_vars(0)? && has_vars(1)?);
    }
    Ok(sa.has_stats != 0)
}
fn lookup_counted(root: PlanRootOpt<'_>, lookup: PgRef<'_, sys::RelOptInfo>) -> Result<bool, SiftError> {
    let planner = sys_ref(root);
    if u64::from(lookup.reloptkind().0) == RELOPT_JOINREL {
        let mut all = true;
        for r in lookup.relids() {
            if let Some(member) = planner.and_then(|p| p.rel(r)) {
                all &= lookup_counted(root, member)?;
            }
        }
        return Ok(all);
    }
    let rte = planner.and_then(|p| p.rte(lookup.relid()));
    let kind = rte.map_or(RTEKind::RTE_RELATION, |rte| rte.rtekind());
    if kind == RTEKind::RTE_VALUES {
        return Ok(true);
    }
    if let Some(rte) = rte.filter(|rte| kind == RTEKind::RTE_FUNCTION && rte.functions().len() == 1) {
        let function = rte.functions().get(0).and_then(PgRef::cast::<sys::RangeTblFunction>);
        if let Some(call) = function.and_then(|f| f.funcexpr()).and_then(PgRef::cast::<sys::FuncExpr>) {
            return Ok(call.args().iter().all(|arg| arg.is_some_and(|arg| arg.tag() == NodeTag::T_Const)));
        }
    }
    if kind != RTEKind::RTE_RELATION {
        return Ok(false);
    }
    for restriction in lookup.baserestrictinfo().of::<sys::RestrictInfo>() {
        if !filter_counted(root, restriction)? {
            return Ok(false);
        }
    }
    Ok(true)
}
fn scan_filtered_bases(root: PlanRootOpt<'_>, relids: PgSet<'_>) -> (bool, f64) {
    let Some(planner) = sys_ref(root) else {
        return (false, 0.0);
    };
    let (mut nrel, mut nfilt) = (0, 0);
    let mut min_rows = 0.0f64;
    for r in 1..planner.simple_rel_array_size().max(0) as u32 {
        if !relids.is_empty() && !relids.contains(r) {
            continue;
        }
        let Some(rel) = planner.rel(r).filter(|rel| u64::from(rel.reloptkind().0) == RELOPT_BASEREL) else {
            continue;
        };
        nrel += 1;
        if !rel.baserestrictinfo().is_empty() {
            nfilt += 1;
        }
        let rmax = rel.rows().max(1.0);
        min_rows = if nrel == 1 { rmax } else { min_rows.min(rmax) };
    }
    let is_corr = nrel >= 2 && nfilt >= 2;
    (is_corr, if is_corr { min_rows } else { 0.0 })
}
pub(super) fn relation_subroot<'a>(root: PlanRootOpt<'a>, rel: RelOpt<'a>, relid: u32) -> PlanRootOpt<'a> {
    let rte = sys_ref(root).and_then(|p| p.rte(relid));
    match rte.map_or(RTEKind::RTE_RELATION, |rte| rte.rtekind()) {
        RTEKind::RTE_SUBQUERY => host_ref(rel.and_then(|rel| rel.subroot())),
        RTEKind::RTE_CTE => cte_root_rs(root, rte),
        _ => None,
    }
}
fn correlated_join_cap(root: PlanRootOpt<'_>, lookup: PlanRelOpt<'_>) -> (bool, f64) {
    let Some(rel) = sys_ref(lookup) else {
        return (false, 0.0);
    };
    let kind = u64::from(rel.reloptkind().0);
    if kind == RELOPT_JOINREL {
        return scan_filtered_bases(root, rel.relids());
    }
    if kind == RELOPT_BASEREL
        && let Some(sub) = relation_subroot(root, Some(rel), rel.relid())
        && sys_ref(Some(sub)).and_then(|s| s.parse()).is_some_and(|parse| parse.set_operations().is_none())
    {
        return scan_filtered_bases(Some(sub), PgSet::EMPTY);
    }
    (false, 0.0)
}
pub fn lookup_keys_guess_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    att: i16,
    lookup: PlanRelOpt<'_>,
) -> Result<f64, SiftError> {
    let (is_corr, corr_cap) = correlated_join_cap(root, lookup);
    let target = sys_ref(lookup);
    let counted = match target {
        Some(target) => lookup_counted(root, target)?,
        None => true,
    };
    let lrows = target.map_or(0.0, |target| target.rows());
    let rows = lrows.max(1.0);
    let mut stat = None;
    if (is_corr && corr_cap > rows) || !counted {
        let relid = sys_ref(rel).map_or(0, |rel| rel.relid());
        let var = pg::make_var(relid.into(), att as i64, 0, 0, 0, 0)?;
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
    lookups: &[PlanRelOpt<'_>],
    input_rows: f64,
) -> Result<f64, SiftError> {
    let n = atts.len().min(lookups.len());
    let mut g = Vec::with_capacity(n);
    for (&att, &lk) in atts[..n].iter().zip(&lookups[..n]) {
        g.push(if att > 0 { lookup_keys_guess_rs(root, rel, att, lk)? } else { 1.0 });
    }
    let rows = sys_ref(rel).map_or(0.0, |rel| rel.rows());
    Ok(sift_rs_f6_lookups_guess(&atts[..n], &g, n as u32, rows, input_rows))
}
