use super::backend::query;
use super::misc_plan::{has_agg_spec_rs, plan_children};
use super::read::{clamp_row_est, dim_price, pg_cost_params};
use super::{
    PB_TAG_AGG as TAG_AGG, PB_TAG_HASH as TAG_HASH, PB_TAG_LIMIT as TAG_LIMIT, PB_TAG_MATERIAL as TAG_MATERIAL,
    PB_TAG_SORT as TAG_SORT, PB_TAG_SUBQUERY_SCAN as TAG_SUBQUERY_SCAN, PB_TAG_UNIQUE as TAG_UNIQUE, PathOpt, PlanOpt,
    RelOpt, RootOpt, StmtOpt, TAG_CTE_SCAN, TAG_MEMOIZE, TAG_RESULT, backend, opt_abi, pg_mcxt_delete, tag_of,
};
use crate::plan::consts::{
    BTREE_AM_OID, F_JSONB_ARRAY_ELEMENTS, F_JSONB_ARRAY_ELEMENTS_TEXT, F_JSONB_EACH, F_JSONB_EACH_TEXT,
    F_JSONB_TO_RECORDSET, INNER_VAR, OUTER_VAR, SIFT_SUBSELECT_RUN_OPS,
};
use crate::plan::host::pg;
use sift_cost::{
    PlanCostSummary, plan_cached_probe_cost_exact as plan_cached_probe_cost, plan_equiv_cost, plan_no_costlier,
    plan_no_costlier_plain,
};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg::{self as sys, JoinType, NodeTag, RTEKind};
use sift_plan_ir::PathCost;
type Plan<'a> = PgRef<'a, sys::Plan>;
fn rel_class_info(relid: u32) -> Result<Option<(u32, f64, f64, u32)>, SiftError> {
    if relid == 0 {
        return Ok(None);
    }
    let class = pg::lookup_class(u64::from(relid))?;
    Ok((class.found != 0).then_some((class.am as u32, class.pages.max(1.0), class.tuples, class.tablespace as u32)))
}
fn plan_of(node: Option<PgRef<'_, sys::Node>>) -> PlanOpt<'_> {
    node.and_then(PgRef::cast)
}
fn total_cost(plan: PlanOpt<'_>) -> f64 {
    plan.map_or(0.0, |r| r.total_cost())
}
fn plan_rows(plan: PlanOpt<'_>) -> f64 {
    plan.map_or(0.0, |r| r.plan_rows())
}
fn subplan(plan: Plan<'_>) -> PlanOpt<'_> {
    plan.node().cast::<sys::SubqueryScan>().and_then(|r| r.subplan())
}
fn cte_plan_id(plan: Plan<'_>) -> i32 {
    plan.node().cast::<sys::CteScan>().map_or(0, |r| r.cte_plan_id())
}
fn scanrelid(plan: Plan<'_>) -> u32 {
    let scan = matches!(
        plan.tag(),
        NodeTag::T_IndexScan | NodeTag::T_IndexOnlyScan | NodeTag::T_FunctionScan | NodeTag::T_BitmapHeapScan
    );
    plan.node().cast::<sys::Scan>().filter(|_| scan).map_or(0, |r| r.scanrelid())
}
fn index_of(plan: Plan<'_>) -> u32 {
    let node = plan.node();
    if let Some(bitmap) = node.cast::<sys::BitmapHeapScan>() {
        let input = bitmap.scan().plan().lefttree();
        return input.and_then(|p| p.node().cast::<sys::BitmapIndexScan>()).map_or(0, |r| r.indexid());
    }
    match (node.cast::<sys::IndexScan>(), node.cast::<sys::IndexOnlyScan>()) {
        (Some(scan), _) => scan.indexid(),
        (_, Some(scan)) => scan.indexid(),
        _ => 0,
    }
}
fn index_quals(plan: Plan<'_>) -> Option<PgListRef<'_, sys::Node>> {
    let node = plan.node();
    match (node.cast::<sys::IndexScan>(), node.cast::<sys::IndexOnlyScan>()) {
        (Some(scan), _) => Some(scan.indexqual()),
        (_, Some(scan)) => Some(scan.indexqual()),
        _ => None,
    }
}
fn under_wrappers(mut p: Plan<'_>) -> PlanOpt<'_> {
    for _ in 0..32 {
        let next = match tag_of(Some(p)) {
            TAG_LIMIT | TAG_MATERIAL | TAG_MEMOIZE | TAG_RESULT => p.lefttree(),
            TAG_SUBQUERY_SCAN => subplan(p),
            _ => break,
        };
        p = next?;
    }
    Some(p)
}
fn cached_probe_run_cost(stmt: StmtOpt<'_>, inner: Plan<'_>) -> Result<f64, SiftError> {
    let params = pg_cost_params();
    let Some(scan) = under_wrappers(inner) else {
        return Ok(-1.0);
    };
    let (scan_rows, scan_total) = (scan.plan_rows(), scan.total_cost());
    let indexid = index_of(scan);
    if indexid == 0 {
        return Ok(-1.0);
    }
    let scanrelid = scanrelid(scan);
    let Some((idx_am, _, _, _)) = rel_class_info(indexid)? else {
        return Ok(-1.0);
    };
    if idx_am != BTREE_AM_OID {
        return Ok(-1.0);
    }
    if backend::sift_range::format_one_index(indexid.into())? != 0 {
        return Ok(scan_total + if scan != inner { SIFT_SUBSELECT_RUN_OPS * params.cpu_operator_cost } else { 0.0 });
    }
    let rte = scanrelid.checked_sub(1).and_then(|i| stmt?.rtable().get(i as usize));
    let Some(rte) = rte.and_then(PgRef::cast::<sys::RangeTblEntry>) else {
        return Ok(-1.0);
    };
    let relid = rte.relid();
    let Some((_, pages, reltuples, tblspc)) = rel_class_info(relid)? else {
        return Ok(-1.0);
    };
    let mut fetch_rows = scan_rows;
    let mut per_row_qual = 0.0;
    let scan_qual = scan.qual();
    if !scan_qual.is_empty() {
        per_row_qual = pg::qual_cost(scan_qual.as_ptr().cast(), core::ptr::null_mut(), 0)?.per_tuple;
    }
    if scan.tag() == NodeTag::T_BitmapHeapScan {
        fetch_rows = fetch_rows.max(plan_rows(scan.lefttree()));
    } else if let Some(quals) = index_quals(scan).filter(|_| !scan_qual.is_empty()) {
        let count = quals.len() as i64;
        let index = pg::lookup_index(indexid.into(), count)?;
        let unique = index.found != 0
            && index.flags & 1 != 0
            && index.flags & 2 != 0
            && index.keys > 0
            && count == index.keys
            && index.flags & 16 != 0;
        if !unique {
            let (sel, rt) = backend::run::path_properties::plan_qual_sel(
                opt_abi(stmt),
                scan_qual.as_ptr().cast(),
                scanrelid.into(),
                relid.into(),
            )?;
            let mut est = if sel > 0.0 { scan_rows / sel } else { rt };
            if rt > 0.0 {
                est = est.min(rt);
            }
            fetch_rows = fetch_rows.max(clamp_row_est(est));
        }
    }
    let tc = pg::page_costs(tblspc.into())?;
    Ok(plan_cached_probe_cost(
        pages,
        fetch_rows,
        scan_total,
        per_row_qual,
        reltuples,
        tc.random,
        scan != inner,
        &params,
    ))
}
fn is_lateral_jsonb_unnest(stmt: StmtOpt<'_>, plan: Plan<'_>) -> bool {
    let Some(scan) = plan.node().cast::<sys::FunctionScan>() else {
        return false;
    };
    let mut funcs = scan.functions();
    let relid = scan.scan().scanrelid();
    if funcs.is_empty()
        && let Some(index) = relid.checked_sub(1)
    {
        let rte = stmt.and_then(|stmt| stmt.rtable().get(index as usize));
        if let Some(rte) = rte.and_then(PgRef::cast::<sys::RangeTblEntry>)
            && rte.rtekind() == RTEKind::RTE_FUNCTION
        {
            funcs = rte.functions();
        }
    }
    if funcs.len() != 1 {
        return false;
    }
    let function = funcs.get(0).and_then(|f| f.cast::<sys::RangeTblFunction>()).and_then(|r| r.funcexpr());
    function.and_then(|f| f.cast::<sys::FuncExpr>()).is_some_and(|call| {
        matches!(
            u64::from(call.funcid()),
            F_JSONB_EACH
                | F_JSONB_EACH_TEXT
                | F_JSONB_ARRAY_ELEMENTS
                | F_JSONB_ARRAY_ELEMENTS_TEXT
                | F_JSONB_TO_RECORDSET
        )
    })
}
fn first_fanout(plans: PgListRef<'_, sys::Node>) -> Result<Option<f64>, SiftError> {
    for plan in plans {
        let fanout = rewritten_unnest_fanout(plan_of(plan))?;
        if fanout > 0.0 {
            return Ok(Some(fanout));
        }
    }
    Ok(None)
}
fn rewritten_unnest_fanout(plan: PlanOpt<'_>) -> Result<f64, SiftError> {
    let Some(plan) = plan else {
        return Ok(-1.0);
    };
    match plan.tag() {
        NodeTag::T_CustomScan => {
            if has_agg_spec_rs(Some(plan)) {
                let fraction = backend::sift_range::scan_fraction(plan.as_ptr().cast())?;
                if fraction >= 0.0 {
                    return Ok(fraction);
                }
            }
        }
        NodeTag::T_SubqueryScan => {
            let fanout = rewritten_unnest_fanout(subplan(plan))?;
            if fanout > 0.0 {
                return Ok(fanout);
            }
        }
        _ => {}
    }
    let appends = matches!(plan.tag(), NodeTag::T_CustomScan | NodeTag::T_Append | NodeTag::T_MergeAppend);
    if appends && let Some(fanout) = first_fanout(plan_children(plan))? {
        return Ok(fanout);
    }
    let left = rewritten_unnest_fanout(plan.lefttree())?;
    if left > 0.0 {
        return Ok(left);
    }
    rewritten_unnest_fanout(plan.righttree())
}
fn cte_scan_source_att(node: PlanOpt<'_>, attno: i16, depth: i32) -> Option<(i32, i16)> {
    let node = node.filter(|_| depth < 16 && attno > 0)?;
    let targets = node.targetlist();
    if !node.qual().is_empty() {
        return None;
    }
    let tle = targets.get(attno as usize - 1)?.cast::<sys::TargetEntry>()?;
    let vatt = tle.expr()?.cast::<sys::Var>()?.varattno();
    match tag_of(Some(node)) {
        TAG_CTE_SCAN => Some((cte_plan_id(node), vatt)),
        TAG_HASH | TAG_SORT | TAG_UNIQUE | TAG_MATERIAL | TAG_MEMOIZE | TAG_AGG => {
            cte_scan_source_att(node.lefttree(), vatt, depth + 1)
        }
        _ => None,
    }
}
fn equi_join(node: Plan<'_>) -> Option<(PgRef<'_, sys::Join>, PgListRef<'_, sys::Node>)> {
    let node = node.node();
    match (node.cast::<sys::HashJoin>(), node.cast::<sys::MergeJoin>()) {
        (Some(hash), _) => Some((hash.join(), hash.hashclauses())),
        (_, Some(merge)) => Some((merge.join(), merge.mergeclauses())),
        _ => None,
    }
}
fn same_cte_self_join(node: Plan<'_>) -> bool {
    let Some((join, clauses)) = equi_join(node) else {
        return false;
    };
    let jtype = join.jointype();
    let joins = jtype == JoinType::JOIN_INNER || jtype == JoinType::JOIN_SEMI;
    if !node.qual().is_empty() || !joins || !join.joinqual().is_empty() || clauses.is_empty() {
        return false;
    }
    let mut cte_id = -1i32;
    for clause in clauses {
        let Some(op) = clause.and_then(|c| c.cast::<sys::OpExpr>()).filter(|op| op.tag() == NodeTag::T_OpExpr) else {
            return false;
        };
        let args = op.args();
        let var = |i| args.get(i).and_then(|a| a.cast::<sys::Var>());
        let (2, Some(a0), Some(a1)) = (args.len(), var(0), var(1)) else {
            return false;
        };
        let (lvno, rvno) = (a0.varno() as u32, a1.varno() as u32);
        let (out_att, in_att) = if lvno == OUTER_VAR && rvno == INNER_VAR {
            (a0.varattno(), a1.varattno())
        } else if lvno == INNER_VAR && rvno == OUTER_VAR {
            (a1.varattno(), a0.varattno())
        } else {
            return false;
        };
        let Some((l_cte, l_att)) = cte_scan_source_att(node.lefttree(), out_att, 0) else {
            return false;
        };
        let Some((r_cte, r_att)) = cte_scan_source_att(node.righttree(), in_att, 0) else {
            return false;
        };
        if l_cte != r_cte || l_att != r_att || (cte_id >= 0 && l_cte != cte_id) {
            return false;
        }
        cte_id = l_cte;
    }
    cte_id >= 0
}
fn cte_scan_est_rows(stmt: StmtOpt<'_>, node: Plan<'_>) -> f64 {
    let (Some(stmt), NodeTag::T_CteScan) = (stmt, node.tag()) else {
        return 0.0;
    };
    let node_rows = node.plan_rows();
    let sub = cte_plan_id(node).checked_sub(1).and_then(|i| usize::try_from(i).ok());
    let Some(sub) = sub.and_then(|i| plan_of(stmt.subplans().get(i))) else {
        return node_rows;
    };
    let mut est = node_rows;
    let (Some(left), Some(mut inner)) = (sub.lefttree(), sub.righttree()) else {
        return est;
    };
    let is_semi = equi_join(sub).is_some_and(|(join, _)| join.jointype() == JoinType::JOIN_SEMI);
    while matches!(tag_of(Some(inner)), TAG_HASH | TAG_SORT | TAG_MATERIAL) {
        let Some(next) = inner.lefttree() else {
            break;
        };
        inner = next;
    }
    let tag = inner.tag();
    let probed = matches!(tag, NodeTag::T_IndexOnlyScan | NodeTag::T_IndexScan | NodeTag::T_BitmapHeapScan);
    let ok_kind = tag == NodeTag::T_Unique || tag == NodeTag::T_Agg || (is_semi && probed);
    if inner.plan_rows() > est && ok_kind && left.plan_rows() > 0.0 {
        est = est.max(inner.plan_rows().min(left.plan_rows()));
    }
    est
}
fn plan_equiv_walk(
    stmt: StmtOpt<'_>,
    node: PlanOpt<'_>,
    unnest_fanout: f64,
) -> Result<(f64, f64, f64, bool), SiftError> {
    let Some(node) = node else {
        return Ok((0.0, 1.0, 0.0, false));
    };
    let (lefttree, righttree) = (node.lefttree(), node.righttree());
    let (node_rows, node_total) = (node.plan_rows(), node.total_cost());
    let tag = node.tag();
    if tag == NodeTag::T_CteScan {
        let eff = cte_scan_est_rows(stmt, node);
        let rs = if node_rows > 0.0 { eff / node_rows } else { 1.0 };
        return Ok((node_total, rs, eff, false));
    }
    if let (Some(nest), Some(_), Some(right)) = (node.node().cast::<sys::NestLoop>(), lefttree, righttree) {
        let cpu_tup = query::guc_costs().tuple_cost;
        if !nest.nest_params().is_empty() || !right.ext_param().is_empty() {
            let run = cached_probe_run_cost(stmt, right)?;
            if run >= 0.0 {
                let (oc, os, orows, _) = plan_equiv_walk(stmt, lefttree, unnest_fanout)?;
                let probe_rows = (node_rows * os).max(orows * right.plan_rows());
                return Ok(((oc + orows * run + probe_rows * cpu_tup).min(node_total), os, probe_rows, true));
            }
        }
        if unnest_fanout > 0.0 && right.plan_rows() > unnest_fanout && is_lateral_jsonb_unnest(stmt, right) {
            let (oc, _, orows, op) = plan_equiv_walk(stmt, lefttree, unnest_fanout)?;
            if op {
                let eff_pairs = orows * unnest_fanout;
                let rs = (eff_pairs / node_rows.max(1.0)).min(1.0);
                let cost = oc + orows * right.total_cost() + eff_pairs * cpu_tup;
                return Ok((cost.min(node_total), rs, eff_pairs, true));
            }
        }
    }
    if tag == NodeTag::T_SubqueryScan {
        let sub = subplan(node);
        let (sc, ss, srows, sp) = plan_equiv_walk(stmt, sub, unnest_fanout)?;
        let above = (node_total - total_cost(sub)).max(0.0);
        return Ok((plan_equiv_cost(node_total, above, sc, ss), ss, srows, sp));
    }
    if tag == NodeTag::T_Append || tag == NodeTag::T_MergeAppend {
        let (mut sum, mut raw, mut w_rows, mut s_rows, mut e_rows) = (0.0, 0.0, 0.0, 0.0, 0.0);
        let mut any_probe = false;
        for child in plan_children(node) {
            let child = plan_of(child);
            let (cc, cs, crows, cp) = plan_equiv_walk(stmt, child, unnest_fanout)?;
            sum += cc;
            raw += total_cost(child);
            w_rows += plan_rows(child);
            s_rows += plan_rows(child) * cs;
            e_rows += crows;
            any_probe |= cp;
        }
        let rs = if w_rows > 0.0 { s_rows / w_rows } else { 1.0 };
        return Ok((plan_equiv_cost(node_total, (node_total - raw).max(0.0), sum, rs), rs, e_rows, any_probe));
    }
    let (lc, ls, lrows, lp) = plan_equiv_walk(stmt, lefttree, unnest_fanout)?;
    let (rc, rs, rrows, rp) = plan_equiv_walk(stmt, righttree, unnest_fanout)?;
    let scale = ls * rs;
    let mut eff = node_rows * scale;
    if same_cte_self_join(node) {
        eff = eff.max(lrows.min(rrows));
    }
    let above = (node_total - (total_cost(lefttree) + total_cost(righttree))).max(0.0);
    Ok((plan_equiv_cost(node_total, above, lc + rc, scale), scale, eff, lp || rp))
}
pub fn plan_equiv_cost_rs(plain: StmtOpt<'_>, rewritten: StmtOpt<'_>) -> Result<f64, SiftError> {
    let Some(tree) = plain.and_then(|r| r.plan_tree()) else {
        return Ok(0.0);
    };
    let fanout = match rewritten {
        Some(stmt) => rewritten_unnest_fanout(stmt.plan_tree())?,
        None => -1.0,
    };
    let (cost, _, _, _) = plan_equiv_walk(plain, Some(tree), fanout)?;
    Ok(cost)
}
pub fn plan_no_costlier_rs(a: PlanOpt<'_>, b: PlanOpt<'_>, fuzz: f64) -> Result<bool, SiftError> {
    let pa = backend::sift_range::compare_paths(a.as_ptr().cast(), b.as_ptr().cast())?;
    Ok(plan_no_costlier(
        PathCost { disabled_nodes: pa.left_disabled as i32, startup: 0.0, total: pa.left_cost },
        PathCost { disabled_nodes: pa.right_disabled as i32, startup: 0.0, total: pa.right_cost },
        fuzz,
    ))
}
pub fn plan_no_costlier_plain_rs(
    rewritten: StmtOpt<'_>,
    plain: StmtOpt<'_>,
    fuzz: f64,
    plain_cost_out: Option<&mut f64>,
) -> Result<bool, SiftError> {
    let tree = |stmt: StmtOpt<'_>| stmt.and_then(|r| r.plan_tree()).as_ptr().cast();
    let pa = backend::sift_range::compare_paths(tree(rewritten), tree(plain))?;
    let (da, db, ca, cb) = (pa.left_disabled as i32, pa.right_disabled as i32, pa.left_cost, pa.right_cost);
    let (has_equiv, equiv) = if da == db && db == 0 {
        let scratch = pg::create_context(core::ptr::null_mut(), c"sift cost compare".as_ptr().cast())?;
        let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(scratch.cast()) };
        let res = plan_equiv_cost_rs(plain, rewritten);
        drop(_old_mcxt);
        let _ = pg_mcxt_delete(scratch.cast());
        (true, res?)
    } else {
        (false, 0.0)
    };
    let (ok, eff_plain) = plan_no_costlier_plain(
        PathCost { disabled_nodes: da, startup: 0.0, total: ca },
        PlanCostSummary {
            cost: PathCost { disabled_nodes: db, startup: 0.0, total: cb },
            equiv_total: if has_equiv { Some(equiv) } else { None },
        },
        fuzz,
    );
    if let Some(slot) = plain_cost_out {
        *slot = eff_plain;
    }
    Ok(ok)
}
fn strip_pg17_disable_cost(cost: f64) -> f64 {
    let caps = unsafe { crate::plan::bridge::support::sift_pg_plan_caps() };
    if caps.tracks_disabled_nodes {
        return cost;
    }
    let dc = crate::plan::host::snapshot::path_settings().disable_cost;
    if dc > 0.0 && cost >= dc { cost - (cost / dc).floor() * dc } else { cost }
}
/// [`dim_price`] without the disable cost that PostgreSQL 17 adds to a switched-off path.
pub(crate) fn enabled_dim_price(
    root: RootOpt<'_>,
    path: PathOpt<'_>,
    keyed: bool,
    fact_relid: u32,
    fact: RelOpt<'_>,
) -> Result<f64, SiftError> {
    Ok(strip_pg17_disable_cost(dim_price(root, path, keyed, fact_relid, fact)?))
}
