use super::backend::query;
use super::card::{
    CardQueryBuf, build_card_query, card_expr_pred, const_array_len_rs, fill_c_card_query, int_order_kept, leaf_of,
    may_leak,
};
use super::price::ordering_op_rs;
use super::range::range_join_rows_rs;
use super::{backend, index_ref, rel_ref};
use super::{bms_membership, list_first, list_len, list_nth, node_tag, pg_lappend, pg_lappend_ref, pg_list_free};
use crate::pg::{NodeOpt, PlanIndexOpt, PlanRelOpt, PlanRootOpt};
use crate::plan::consts::{
    BMS_SINGLETON, RELOPT_BASEREL, SIFT_AGG_CARD_TRUST, SIFT_CSTAT_HAS_RANGE, TAG_OPEXPR, TAG_VAR,
};
use crate::plan::cost::model::SiftCardEst;
use crate::plan::host::pg;
use crate::plan::pb::core::{CardStatsExt, CardStatsView, card_estimate_buf, card_sample_kept_buf};
use core::ptr;
use sift_abi::{HostRelOptInfo, PgNode};
use sift_cost::card_stats::CARD_MAX_PREDS;
use sift_cost::{card_rel_should_apply, card_shape_prune_factor};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg::{BoolExpr, BoolExprType, Node, RestrictInfo};
fn pg_counted(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    cq: &CardQueryBuf<'_>,
    est: &SiftCardEst,
) -> Result<bool, SiftError> {
    let ri = query::rel_info(rel.as_ptr().cast());
    let relid = ri.relid;
    for i in 0..cq.npreds {
        if !est.shared[i] || cq.eq[i].is_none() {
            continue;
        }
        if pg::mcv_hit(crate::pg::opt_abi(root), cq.eq[i], relid as i64)? != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}
fn card_rel_apply(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    sv: CardStatsView<'_>,
    cq: &mut CardQueryBuf<'_>,
) -> Result<bool, SiftError> {
    if sv.get().rows_from_pg {
        return Ok(false);
    }
    let est = card_estimate_buf(sv, cq)?;
    if est.confidence < SIFT_AGG_CARD_TRUST || pg_counted(root, rel, cq, &est)? {
        return Ok(false);
    }
    let rest_sel = if !cq.rest.is_empty() {
        let sa =
            pg::clauselist_selectivity(root.as_ptr().cast(), cq.rest.as_ptr().cast(), 0, 0, core::ptr::null_mut())?;
        sa
    } else {
        1.0
    };
    let mut est_rows = (est.est_rows * rest_sel).round().max(1.0);
    let ub = backend::sift_range::unique_rows(rel)?;
    if ub.bounded != 0 {
        est_rows = est_rows.min((ub.rows as f64).round().max(1.0));
    }
    let ri = query::rel_info(rel.as_ptr().cast());
    if !card_rel_should_apply(est.confidence, est.exact_zero, ri.tuples, cq.npreds as u32, ri.rows, est_rows) {
        return Ok(false);
    }
    query::node_fields::set_rows(crate::pg::opt_abi(rel), est_rows);
    Ok(true)
}
pub(super) fn card_rel_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    view: Option<CardStatsView<'_>>,
) -> Result<bool, SiftError> {
    let Some(sv) = view else {
        return Ok(false);
    };
    if sv.get().rows_from_pg || may_leak(root, rel.as_ptr())? {
        return Ok(false);
    }
    let ri = query::rel_info(rel.as_ptr().cast());
    let clauses = match index_ref(ix) {
        Some(index) if !index.indpred().is_empty() && index.pred_ok() => index.indrestrictinfo(),
        _ => rel_ref(rel).map_or(PgListRef::NIL, |r| r.baserestrictinfo()),
    };
    let mut cq = build_card_query(clauses, ri.relid as u32, ix)?;
    let applied = card_rel_apply(root, rel, sv, &mut cq);
    let _ = pg_list_free(cq.rest.as_ptr().cast());
    applied
}
fn or_clause_kept(
    or_expr: PgRef<'_, BoolExpr>,
    relid: u32,
    ix: PlanIndexOpt<'_>,
    sv: CardStatsView<'_>,
    out_kept: &mut [bool],
) -> Result<bool, SiftError> {
    let arms = or_expr.args();
    if arms.is_empty() {
        return Ok(false);
    }
    out_kept.fill(false);
    let mut arm_kept = vec![false; out_kept.len()];
    for arm in arms.iter() {
        let mut aq = CardQueryBuf::new(4);
        if let Some(and) = arm.and_then(PgRef::cast::<BoolExpr>).filter(|b| b.boolop() == BoolExprType::AND_EXPR) {
            for item in and.args().iter() {
                card_expr_pred(&mut aq, item, relid, ix)?;
            }
        } else {
            card_expr_pred(&mut aq, arm, relid, ix)?;
        }
        if aq.npreds == 0 {
            return Ok(false);
        }
        card_sample_kept_buf(sv, &mut aq, &mut arm_kept)?;
        for (dst, &src) in out_kept.iter_mut().zip(arm_kept.iter()) {
            *dst |= src;
        }
    }
    Ok(true)
}
pub fn card_prune_rs(
    root: PlanRootOpt<'_>,
    rel: *mut HostRelOptInfo,
    ix: PlanIndexOpt<'_>,
    view: Option<CardStatsView<'_>>,
    clauses: PgListRef<'_, Node>,
) -> Result<(f64, *mut PgNode), SiftError> {
    let Some(sv) = view else {
        return Ok((-1.0, clauses.as_ptr().cast()));
    };
    if (sv.get().n_sample == 0 && sv.get().total_granules == 0) || may_leak(root, rel)? {
        return Ok((-1.0, clauses.as_ptr().cast()));
    }
    let ri_info = query::rel_info(rel.cast());
    let relid = ri_info.relid as u32;
    let mut plain = PgListRef::NIL;
    let mut ors = Vec::new();
    for ri in clauses.iter().flatten() {
        if let Some(expr) = ri.cast::<RestrictInfo>().and_then(|r| r.clause()).and_then(PgRef::cast::<BoolExpr>)
            && expr.boolop() == BoolExprType::OR_EXPR
        {
            ors.push((ri, expr));
        } else {
            plain = pg_lappend_ref(plain, Some(ri))?;
        }
    }
    if ors.is_empty() {
        let _ = pg_list_free(plain.as_ptr().cast());
        let mut cq = build_card_query(clauses, relid, ix)?;
        let est = card_estimate_buf(sv, &mut cq)?;
        return Ok((if est.g_total > 0.0 { est.g_eff / est.g_total } else { -1.0 }, cq.rest.as_ptr().cast()));
    }
    if sv.get().n_sample == 0 {
        let _ = pg_list_free(plain.as_ptr().cast());
        return Ok((-1.0, clauses.as_ptr().cast()));
    }
    let ns = sv.get().n_sample as usize;
    let mut kept = vec![true; ns];
    let mut or_kept = vec![false; ns];
    let mut cq = build_card_query(plain, relid, ix)?;
    if cq.npreds > 0 {
        card_sample_kept_buf(sv, &mut cq, &mut kept)?;
    }
    let mut rest = cq.rest;
    for (ri, expr) in ors {
        if or_clause_kept(expr, relid, ix, sv, &mut or_kept)? {
            for (k, &ok) in kept.iter_mut().zip(or_kept.iter()) {
                *k &= ok;
            }
        } else {
            rest = pg_lappend_ref(rest, Some(ri))?;
        }
    }
    let (mut wsurv, mut wall) = (0.0f64, 0.0f64);
    for (g, samp) in sv.sample().iter().enumerate() {
        let w = samp.weight as f64;
        if kept[g] {
            wsurv += w;
        }
        wall += w;
    }
    let _ = pg_list_free(plain.as_ptr().cast());
    Ok((if wall > 0.0 { wsurv / wall } else { -1.0 }, rest.as_ptr().cast()))
}
pub fn card_shape_prune_rs(
    root: PlanRootOpt<'_>,
    rel: *mut HostRelOptInfo,
    ix: PlanIndexOpt<'_>,
    view: Option<CardStatsView<'_>>,
    clauses: PgListRef<'_, Node>,
) -> Result<(f64, *mut PgNode), SiftError> {
    let mut share = 1.0f64;
    let mut others: *mut PgNode = ptr::null_mut();
    let leak = may_leak(root, rel)?;
    let rel_i = query::rel_info(rel.cast());
    let relid = rel_i.relid as u32;
    for ri in clauses.iter().flatten() {
        let ri = ri.as_ptr().cast();
        let mut matched_ov: Option<f64> = None;
        if let Some(sv) = view
            && !leak
        {
            let rii = query::restrict_info(ri);
            let cl = rii.clause;
            if node_tag(cl.cast()) == TAG_OPEXPR {
                let oi = query::tail::op_func_info(cl.cast());
                if list_len(oi.args) == 2
                    && ordering_op_rs(oi.op_or_result_type as u32)?
                    && bms_membership(rii.clause_relids) == BMS_SINGLETON
                {
                    let a0 = int_order_kept(list_first(oi.args).cast())?;
                    let side = if node_tag(a0.cast()) == TAG_VAR { 0 } else { 1 };
                    let vnode = if side == 0 { a0 } else { int_order_kept(list_nth(oi.args, 1).cast())? };
                    let leaf = leaf_of(ix, relid, vnode)?;
                    if leaf >= 0
                        && pg::ast_has_vars(list_nth(oi.args, 1 - side))? == 0
                        && let Some(cs) = sv.leaf_stats(leaf)?
                        && (cs.flags & SIFT_CSTAT_HAS_RANGE) != 0
                    {
                        matched_ov = Some(cs.zone_overlap_ratio);
                    }
                }
            }
        }
        if let (Some(ov), Some(sv)) = (matched_ov, view) {
            let sa = pg::clause_selectivity(root.as_ptr().cast(), ri, 0, 0, core::ptr::null_mut())?;
            share *= card_shape_prune_factor(sa, ov, sv.get().total_granules as f64);
        } else {
            others = pg_lappend(others, ri)?;
        }
    }
    Ok((share, others))
}
pub fn card_undecided_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    view: Option<CardStatsView<'_>>,
) -> Result<Option<Vec<f64>>, SiftError> {
    let Some(sv) = view else {
        return Ok(None);
    };
    if sv.get().n_sample == 0 || may_leak(root, rel.as_ptr())? {
        return Ok(None);
    }
    let Some(rel) = rel_ref(rel) else { return Ok(None) };
    let relid = rel.relid();
    let mut cq = build_card_query(rel.baserestrictinfo(), relid, ix)?;
    let est = card_estimate_buf(sv, &mut cq)?;
    let ncols = sv.get().ncols as usize;
    let mut keep = vec![1.0f64; ncols];
    let n = cq.npreds.min(CARD_MAX_PREDS);
    for i in 0..n {
        let c = cq.preds[i].col as usize;
        if c < ncols {
            keep[c] = 0.0;
        }
    }
    for i in 0..n {
        let c = cq.preds[i].col as usize;
        if c < ncols {
            keep[c] = keep[c].max(1.0 - est.decided[i]);
        }
    }
    let ex = backend::run::clause_vars(cq.rest.as_ptr().cast())?;
    let vars = ex.0;
    let actual = ex.1;
    for item in crate::plan::host::client::list_ptrs((vars).cast()) {
        let leaf = leaf_of(ix, relid, item.cast())?;
        if leaf >= 0 && (leaf as usize) < ncols {
            keep[leaf as usize] = 1.0;
        }
    }
    let _ = pg_list_free(vars.cast());
    let _ = pg_list_free(actual.cast());
    let _ = pg_list_free(cq.rest.as_ptr().cast());
    Ok(Some(keep))
}
fn card_apply_rel(root: PlanRootOpt<'_>, rel: PlanRelOpt<'_>) -> Result<(), SiftError> {
    let gf = query::guc_flags();
    let enable_agg = (gf.flags & (1 << 0)) != 0;
    let enable_col = (gf.flags & (1 << 6)) != 0;
    let ri = query::rel_info(rel.as_ptr().cast());
    if (!enable_agg && !enable_col) || ri.kind != RELOPT_BASEREL || may_leak(root, rel.as_ptr())? {
        return Ok(());
    }
    let ub = backend::sift_range::unique_relation(root, rel, ri.tuples)?;
    if ub != 0 {
        return Ok(());
    }
    let cat = query::catalog_oids();
    let col_am = cat.col_am as u32;
    let Some(relation) = rel_ref(rel) else { return Ok(()) };
    let baserestrict = relation.baserestrictinfo();
    for index in relation.indexlist().of::<sift_pg_sys::pg::IndexOptInfo>() {
        let partial = !index.indpred().is_empty();
        if index.relam() != col_am || index.hypothetical() || (partial && !index.pred_ok()) {
            continue;
        }
        let clauses = if partial { index.indrestrictinfo() } else { baserestrict };
        let ix = unsafe { PgRef::from_raw(index.as_ptr().cast()) };
        let mut cq = build_card_query(clauses, relation.relid(), ix)?;
        let mut applied = false;
        if cq.npreds > 0 || partial || ri.tuples == 0.0 {
            let va = backend::sift_range::relation_cardinality(index.indexoid().into(), 0)?;
            if let Some(sv) = unsafe { CardStatsView::from_raw(va.cast()) } {
                applied = card_rel_apply(root, rel, sv, &mut cq)?;
            }
        }
        let _ = pg_list_free(cq.rest.as_ptr().cast());
        if applied {
            return Ok(());
        }
    }
    Ok(())
}
pub(super) unsafe fn rel_paths_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    _rti: u32,
    rte: NodeOpt<'_>,
) -> Result<(), SiftError> {
    let rti_info = query::rte_info(rte.as_ptr().cast());
    if (rti_info.flags & 1) != 0 {
        return Ok(());
    }
    card_apply_rel(root, rel)?;
    range_join_rows_rs(root, rel)?;
    crate::ile::sip_plan::sip_rel_paths_impl(root.as_ptr().cast(), rel.as_ptr().cast(), rte.as_ptr().cast())?;
    unsafe {
        if let (Some(root), Some(rel), Some(rte)) =
            (root, PgRef::from_raw(rel.as_ptr().cast()), PgRef::from_raw(rte.as_ptr().cast()))
        {
            crate::hooks::sift_agg_col_scan_rel_paths(root, rel, rte)?;
        }
    }
    Ok(())
}
pub(crate) fn export_const_array_len(e: *mut PgNode) -> Result<u64, SiftError> {
    Ok(const_array_len_rs(e)? as u64)
}
pub(super) fn export_card_query(
    cl: PgListRef<'_, Node>,
    ix: PlanIndexOpt<'_>,
    o: NodeOpt<'_>,
    ri: u32,
) -> Result<(), SiftError> {
    let cq = build_card_query(cl, ri, ix)?;
    fill_c_card_query(&cq, o)
}
