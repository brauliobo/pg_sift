use super::backend::query;
use super::card_prune::{card_prune_rs, card_shape_prune_rs};
use super::core::{CardStatsExt, CardStatsView};
use super::cost::card_group_estimate_rs;
use super::rules::tid_bounds_rs;
use super::{Expr, RelOpt, backend, pg_lappend_ref, pg_list_free, sys_ref};
use crate::pg::{NodeOpt, PlanIndexOpt, PlanRelOpt, PlanRootOpt};
use crate::plan::consts::{F_EQSEL, FIRST_LOW_INVALID_HEAP_ATT, SELF_ITEM_POINTER_ATTNO};
use crate::plan::cost::pricing::sift_rs_f6_key_skew;
use crate::plan::host::pg;
use core::cell::RefCell;
use sift_abi::pg::{BPCHAROID, TEXTOID, VARCHAROID};
use sift_cost::key_top_excess;
use sift_cost::{block_share_exact, clause_share_exact, parts_open_cost_exact, tid_share_exact, var_clustered};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg::{self as sys, Node, NodeTag};
use sift_plan_ir::PgColStatIr;
const F_SCALARLTSEL: u64 = 103;
const F_SCALARLESEL: u64 = 336;
const F_SCALARGTSEL: u64 = 104;
const F_SCALARGESEL: u64 = 337;
const SIFT_AGG_LIFT_GROUPS: f64 = 1000.0;
pub(super) fn index_view(ix: PlanIndexOpt<'_>) -> Result<Option<CardStatsView<'_>>, SiftError> {
    let Some(index) = sys_ref(ix).filter(|index| !index.hypothetical()) else {
        return Ok(None);
    };
    let va = backend::sift_range::relation_cardinality(index.indexoid().into(), 0)?;
    // SAFETY: the view is NULL or stays in the planner's cache while the index is planned.
    Ok(unsafe { CardStatsView::from_raw(va.cast()) })
}
fn var_correlation(root: PlanRootOpt<'_>, var: Expr<'_>, lead_att: i16, strict_lead: bool) -> Result<f64, SiftError> {
    if lead_att > 0 && var.and_then(|v| v.cast::<sys::Var>()).is_some_and(|v| v.varattno() == lead_att) {
        return Ok(1.0);
    }
    if lead_att < 0 || (strict_lead && lead_att > 0) {
        return Ok(0.0);
    }
    Ok(pg::variable_stats(root.as_ptr().cast(), var.as_ptr().cast(), 2, 0.0)?.value)
}
pub fn ordering_op_rs(opno: u32) -> Result<bool, SiftError> {
    let rest = pg::operator_info(opno as u64)?.restriction; // get_oprrest
    Ok(matches!(rest, F_EQSEL | F_SCALARLTSEL | F_SCALARLESEL | F_SCALARGTSEL | F_SCALARGESEL))
}
fn zone_answers(clause: Expr<'_>) -> Result<bool, SiftError> {
    let Some(clause) = clause else {
        return Ok(false);
    };
    if let Some(bool_expr) = clause.cast::<sys::BoolExpr>() {
        if bool_expr.boolop() != sys::BoolExprType::OR_EXPR && bool_expr.boolop() != sys::BoolExprType::AND_EXPR {
            return Ok(false);
        }
        for arg in bool_expr.args() {
            if !zone_answers(arg)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    match clause.tag() {
        NodeTag::T_NullTest => Ok(true),
        NodeTag::T_OpExpr => ordering_op_rs(clause.cast::<sys::OpExpr>().map_or(0, |op| op.opno())),
        NodeTag::T_ScalarArrayOpExpr => {
            ordering_op_rs(clause.cast::<sys::ScalarArrayOpExpr>().map_or(0, |op| op.opno()))
        }
        _ => Ok(false),
    }
}
/// The variable that an operator compares with a constant or a parameter.
fn compared_var(clause: Expr<'_>) -> Expr<'_> {
    let args = clause.filter(|c| c.tag() == NodeTag::T_OpExpr)?.cast::<sys::OpExpr>()?.args();
    let (2, Some(a0), Some(a1)) = (args.len(), args.get(0), args.get(1)) else {
        return None;
    };
    let value = |n: PgRef<'_, sys::Node>| matches!(n.tag(), NodeTag::T_Const | NodeTag::T_Param);
    if a0.tag() == NodeTag::T_Var && value(a1) {
        Some(a0)
    } else if a1.tag() == NodeTag::T_Var && value(a0) {
        Some(a1)
    } else {
        None
    }
}
fn clause_share(
    root: PlanRootOpt<'_>,
    rel: RelOpt<'_>,
    ri: PgRef<'_, sys::RestrictInfo>,
    lead_att: i16,
    strict_lead: bool,
) -> Result<f64, SiftError> {
    let clause = ri.clause();
    if !zone_answers(clause)? {
        return Ok(1.0);
    }
    let c = match compared_var(clause) {
        Some(var) => var_correlation(root, Some(var), lead_att, strict_lead)?,
        None => {
            let vars = backend::run::unique_vars(clause.as_ptr().cast())?;
            // SAFETY: the unique variables are a new list of nodes.
            let vars = unsafe { PgListRef::<Node>::from_raw(vars.cast()) };
            match vars.get(0).filter(|_| vars.len() == 1) {
                Some(var) => var_correlation(root, Some(var), lead_att, strict_lead)?,
                None => 0.0,
            }
        }
    };
    let gran_rows = query::guc_costs().granule_rows as f64;
    if ri.norm_selec() < 0.0
        && c <= 0.7
        && let Some(rel) = rel
        && rel.tuples() > 0.0
        && rel.rows() > 1.0
    {
        let min_sel = (rel.rows() / rel.tuples()).min(1.0);
        if clause_share_exact(min_sel, 0.0, gran_rows) >= 0.999999 {
            return Ok(1.0);
        }
    }
    let sa = pg::clause_selectivity(root.as_ptr().cast(), ri.as_ptr().cast(), 0, 0, core::ptr::null_mut())?;
    Ok(clause_share_exact(sa, c, gran_rows))
}
pub(crate) fn key_skew_or_excess(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    att: i16,
    excess_args: Option<(f64, f64)>,
) -> Result<f64, SiftError> {
    unsafe {
        if let Some((keys, _)) = excess_args
            && keys <= 0.0
        {
            return Ok(0.0);
        }
        let relid = sys_ref(rel).map_or(0, |rel| rel.relid());
        let var = pg::make_var(relid.into(), att as i64, 0, 0, 0, 0)?;
        let sa = pg::variable_stats(root.as_ptr().cast(), var, 3, 0.0)?;
        if sa.found == 0 {
            return Ok(if excess_args.is_some() { 0.0 } else { 1.0 });
        }
        let nd = sa.distinct_count;
        let null_frac = sa.value;
        let n = sa.count as usize;
        let freqs = if n > 0 && !sa.numbers.is_null() {
            {
                let ptr: *const f32 = sa.numbers.cast();
                crate::guard::opt_slice(ptr, n)
            }
        } else {
            &[]
        };
        let res = match excess_args {
            Some((keys, share)) => {
                let mcv_freqs = freqs.iter().map(|&f| f64::from(f)).collect();
                let stat =
                    PgColStatIr { is_default: false, ndistinct: nd, null_frac, mcv_freqs, ..PgColStatIr::default() };
                key_top_excess(&stat, keys, share)
            }
            None => sift_rs_f6_key_skew(nd, null_frac, freqs.as_ptr(), freqs.len() as u32),
        };
        if !sa.slot.is_null() {
            pg::free_stats_slot(sa.slot)?;
        }
        Ok(res)
    }
}
pub fn sets_groups_rs(
    p: NodeOpt<'_>,
    group_exprs: PgListRef<'_, Node>,
    rows: f64,
    use_card: bool,
) -> Result<f64, SiftError> {
    let api = query::node_fields::aggplan_info(p);
    // SAFETY: the plan holds its planner state and relation.
    let (root, rel) = unsafe { (PgRef::from_raw(api.root.cast()), PgRef::from_raw(api.rel)) };
    let ix_a = backend::sift_range::index_paths::plan_index(p)?;
    // SAFETY: the plan holds its index.
    let ix = unsafe { PgRef::from_raw(ix_a.index) };
    let lock_k = ix_a.lock_key;
    let sp = query::node_fields::spec_info(api.spec);
    let nkeys = sp.keys;
    let nsets = sp.sets_count as usize;
    let mut total = 0.0f64;
    let est_one = |exprs: PgListRef<'_, Node>| -> Result<f64, SiftError> {
        if use_card {
            card_group_estimate_rs(root, rel, ix, exprs, rows)
        } else {
            pg::estimate_groups(root.as_ptr().cast(), exprs.as_ptr().cast(), rows)
        }
    };
    if nsets == 0 {
        total = if nkeys == 0 { 1.0 } else { est_one(group_exprs)? };
    } else {
        // SAFETY: a spec with sets has one mask for each.
        let masks = unsafe { crate::guard::opt_slice(sp.sets.cast::<u32>().cast_const(), nsets) };
        for &mask in masks {
            if mask == 0 {
                total += 1.0;
                continue;
            }
            let mut set_exprs = PgListRef::NIL;
            for (j, expr) in group_exprs.iter().enumerate() {
                if (mask & (1u32 << j)) != 0 {
                    set_exprs = pg_lappend_ref(set_exprs, expr)?;
                }
            }
            if set_exprs.is_empty() {
                total += 1.0;
            } else {
                let g = est_one(set_exprs);
                let _ = pg_list_free(set_exprs.as_ptr().cast());
                total += g?;
            }
        }
    }
    Ok(if lock_k > 0 { total.min(lock_k as f64) } else { total })
}
pub(super) fn reported_groups_rs(
    p: NodeOpt<'_>,
    group_exprs: PgListRef<'_, Node>,
    groups: f64,
) -> Result<f64, SiftError> {
    let api = query::node_fields::aggplan_info(p);
    let sp = query::node_fields::spec_info(api.spec);
    let ix_a = backend::sift_range::index_paths::plan_index(p)?;
    let lift_rows = ix_a.lift_rows;
    if lift_rows <= 0.0 || sp.keys == 0 {
        return Ok(groups);
    }
    let lifted = sets_groups_rs(p, group_exprs, lift_rows, true)?;
    Ok(groups.max(lifted.min(groups + SIFT_AGG_LIFT_GROUPS)))
}
fn clauses_prune(
    root: PlanRootOpt<'_>,
    rel: RelOpt<'_>,
    clauses: PgListRef<'_, Node>,
    lead_att: i16,
    strict_lead: bool,
) -> Result<f64, SiftError> {
    let mut share = 1.0f64;
    for ri in clauses.of::<sys::RestrictInfo>() {
        share *= clause_share(root, rel, ri, lead_att, strict_lead)?;
    }
    Ok(share)
}
fn tid_share(view: Option<CardStatsView<'_>>, lo: u64, hi: u64) -> f64 {
    let Some(sv) = view else {
        return -1.0;
    };
    let samples = sv.sample();
    if samples.is_empty() {
        return -1.0;
    }
    let mins: Vec<u64> = samples.iter().map(|s| s.tid_min).collect();
    let maxs: Vec<u64> = samples.iter().map(|s| s.tid_max).collect();
    tid_share_exact(&mins, &maxs, lo, hi)
}
fn block_share(reloid: u32, lo: u64, hi: u64, lead_att: i16) -> Result<f64, SiftError> {
    let ba = backend::sift_range::index_paths::visible_blocks(reloid as u64)?;
    let gc = query::guc_costs();
    Ok(block_share_exact(ba, lo, hi, lead_att != 0, gc.granule_rows as f64))
}
#[derive(Copy, Clone, Default)]
struct TblPruneMemo {
    root: usize,
    plan_epoch: u64,
    relid: u32,
    clauses: usize,
    nclauses: i32,
    lead_att: i16,
    share: f64,
}
sift_pg_base::pg_backend_local! {
    static TBL_PRUNE_MEMO: RefCell<([TblPruneMemo; 8], usize)> =
        RefCell::new(([TblPruneMemo::default(); 8], 0));
}
pub(crate) fn table_prune_rs(
    root: PlanRootOpt<'_>,
    relid: u32,
    clauses: PgListRef<'_, Node>,
    lead_att: i16,
) -> Result<f64, SiftError> {
    let gf = query::guc_flags();
    let plan_epoch = gf.path_flags;
    let key = TblPruneMemo {
        root: root.as_ptr().addr(),
        plan_epoch,
        relid,
        clauses: clauses.as_ptr().addr(),
        nclauses: clauses.len() as i32,
        lead_att,
        share: 0.0,
    };
    if plan_epoch != 0 {
        let hit = TBL_PRUNE_MEMO.with(|m| {
            let (arr, _) = *m.borrow();
            arr.iter()
                .find(|e| {
                    e.plan_epoch == plan_epoch
                        && e.root == key.root
                        && e.relid == relid
                        && e.clauses == key.clauses
                        && e.nclauses == key.nclauses
                        && e.lead_att == lead_att
                })
                .map(|e| e.share)
        });
        if let Some(sh) = hit {
            return Ok(sh);
        }
    }
    let planner = sys_ref(root);
    let reloid = planner.and_then(|p| p.rte(relid)).map_or(0, |rte| rte.relid());
    let rel = planner.and_then(|p| p.rel(relid));
    let (bounded, lo, hi, rest) = tid_bounds_rs(relid, clauses)?;
    let share = if !bounded {
        clauses_prune(root, rel, clauses, lead_att, false)?
    } else {
        let va = backend::sift_range::relation_cardinality(reloid.into(), 1)?;
        // SAFETY: the view is NULL or stays in the planner's cache while the relation is planned.
        let ts = tid_share(unsafe { CardStatsView::from_raw(va.cast()) }, lo, hi);
        let base_sh = if ts >= 0.0 { ts } else { block_share(reloid, lo, hi, lead_att)? };
        base_sh * clauses_prune(root, rel, rest, lead_att, false)?
    };
    if plan_epoch != 0 {
        TBL_PRUNE_MEMO.with(|m| {
            let mut bm = m.borrow_mut();
            let idx = bm.1;
            bm.0[idx] = TblPruneMemo { share, ..key };
            bm.1 = (idx + 1) & 7;
        });
    }
    Ok(share)
}
pub fn lead_heap_att_rs(ix: PlanIndexOpt<'_>) -> Result<i16, SiftError> {
    if ix.is_none() {
        return Ok(0);
    }
    let ca = backend::sift_range::index_paths::leading_attribute(ix.as_ptr())?;
    Ok(ca as i16)
}
fn clause_indexed(
    relid: u32,
    ix: PlanIndexOpt<'_>,
    tid_ok: bool,
    ri: PgRef<'_, sys::RestrictInfo>,
) -> Result<bool, SiftError> {
    let attrs = pg::ast_varattnos(ri.clause().as_ptr().cast(), relid.into())?;
    for a in crate::plan::pb::bms_members((attrs).cast()) {
        let att = (a + FIRST_LOW_INVALID_HEAP_ATT) as i16;
        if tid_ok && att == SELF_ITEM_POINTER_ATTNO {
            continue;
        }
        let ca = backend::sift_range::index_column(ix, att as i64, 0)?;
        if ca.column < 0 {
            return Ok(false);
        }
    }
    Ok(true)
}
fn param_zone_clause(ri: PgRef<'_, sys::RestrictInfo>) -> Result<bool, SiftError> {
    let clause = ri.clause().as_ptr().cast();
    let vars = backend::run::expression_vars(clause)?;
    // SAFETY: the variables are a new list of nodes.
    let vars = unsafe { PgListRef::<Node>::from_raw(vars.cast()) };
    let t = match vars.get(0).filter(|_| vars.len() == 1) {
        Some(var) => pg::expression_info(var.as_ptr().cast())?.ty as u32,
        None => 0,
    };
    if t == 0 || t == TEXTOID || t == VARCHAROID || t == BPCHAROID {
        return Ok(false);
    }
    Ok(backend::sift_range::index_paths::has_param(clause)? != 0)
}
pub fn f_prune(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    view: Option<CardStatsView<'_>>,
    granules: f64,
    lead: i16,
    clauses: PgListRef<'_, Node>,
) -> Result<f64, SiftError> {
    let target = sys_ref(rel);
    let relid = target.map_or(0, |rel| rel.relid());
    let mut indexed = PgListRef::NIL;
    for ri in clauses.of::<sys::RestrictInfo>() {
        if clause_indexed(relid, ix, view.is_some(), ri)? {
            indexed = pg_lappend_ref(indexed, Some(ri.node()))?;
        }
    }
    let (zones, mut rest) = card_prune_rs(root, rel, ix, view, indexed)?;
    let (tbounded, lo, hi, others) = tid_bounds_rs(relid, rest)?;
    let tids = if tbounded { tid_share(view, lo, hi) } else { -1.0 };
    if tids >= 0.0 {
        rest = others;
    }
    let (shape_sh, rest2) = card_shape_prune_rs(root, rel, ix, view, rest)?;
    let mut share = shape_sh * (if zones < 0.0 { 1.0 } else { zones }) * (if tids < 0.0 { 1.0 } else { tids });
    for ri in rest2.of::<sys::RestrictInfo>() {
        let eff_lead = if lead > 0 || (view.is_some() && param_zone_clause(ri)?) { lead } else { -1 };
        share *= clause_share(root, target, ri, eff_lead, true)?;
    }
    Ok(share.max(1.0 / granules).min(1.0))
}
pub fn index_prune_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    clauses: PgListRef<'_, Node>,
) -> Result<f64, SiftError> {
    let view = index_view(ix)?;
    let granules = match view {
        Some(sv) => sv.get().total_granules.max(1) as f64,
        None => {
            let tuples = sys_ref(rel).map_or(0.0, |rel| rel.tuples());
            (tuples.max(1.0) / (query::guc_costs().granule_rows as f64)).ceil().max(1.0)
        }
    };
    let lead = lead_heap_att_rs(ix)?;
    f_prune(root, rel, ix, view, granules, lead, clauses)
}
pub(crate) fn parts_open_cost_rs(
    base: f64,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    parts: f64,
) -> Result<f64, SiftError> {
    let rows = match index_view(ix)? {
        Some(sv) => sv.get().total_live_rows.max(1) as f64,
        None => sys_ref(rel).map_or(0.0, |rel| rel.tuples()).max(1.0),
    };
    let gc = query::guc_costs();
    Ok(parts_open_cost_exact(base, parts, rows, gc.granule_rows as f64, gc.operator_cost))
}
pub(super) fn export_var_clustered(r: PlanRootOpt<'_>, v: Expr<'_>, ld: i16) -> Result<f64, SiftError> {
    Ok(var_clustered(var_correlation(r, v, ld, true)?, false))
}
pub fn clause_prune_rs(root: PlanRootOpt<'_>, clauses: PgListRef<'_, Node>, lead_att: i16) -> Result<f64, SiftError> {
    clauses_prune(root, None, clauses, lead_att, true)
}
pub(super) fn stats_parts(view: Option<CardStatsView<'_>>) -> f64 {
    view.map_or(1.0, |sv| (sv.get().nfiles as f64).max(1.0))
}
