//! Split from `pb/card.rs`: cardinality application, granule pruning,
//! shape pruning, undecided columns, and `sift_agg_rel_paths`.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;
use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_cost::card_stats::CARD_MAX_PREDS;
use sift_cost::{card_rel_should_apply, card_shape_prune_factor};
use sift_host::SiftError;

use crate::plan::cost::model::{SiftCardEst, SiftCardStatsView};

use super::card::{
    CardQueryBuf, build_card_query, card_expr_pred, const_array_len_rs, fill_c_card_query,
    int_order_kept, leaf_of, may_leak,
};
use super::core_bridge::{card_estimate_rs, card_sample_kept_rs};
use super::price::ordering_op_rs;
use super::range::range_join_rows_rs;
use super::{
    PB_TAG_BOOLEXPR as TAG_BOOLEXPR, bms_membership, list_len, list_nth, node_tag, pg_lappend,
    pg_list_free,
};
use crate::plan::consts::{TAG_OPEXPR, TAG_VAR};

use crate::plan::consts::{
    AND_EXPR, BMS_SINGLETON, OR_EXPR, RELOPT_BASEREL, SIFT_AGG_CARD_TRUST, SIFT_CSTAT_HAS_RANGE,
};

fn zero_card_est() -> SiftCardEst {
    SiftCardEst {
        total_live_rows: 0.0,
        est_rows: 0.0,
        selectivity: 0.0,
        g_eff: 0.0,
        g_total: 0.0,
        b_pred_comp: 0.0,
        b_pay_dec: 0.0,
        key_correlation: 0.0,
        confidence: 0.0,
        exact_zero: false,
        used_scope_l2: false,
        decided: [0.0; CARD_MAX_PREDS],
        shared: [false; CARD_MAX_PREDS],
        has_uncovered_quals: false,
    }
}

fn pg_counted(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRelOptInfo,
    cq: &CardQueryBuf,
    est: &SiftCardEst,
) -> Result<bool, SiftError> {
    let ri = query::rel_info(rel.cast_mut().cast());
    let relid = ri.relid;
    for i in 0..cq.npreds {
        if !est.shared[i] || cq.eq[i].is_null() {
            continue;
        }
        if pg_leaf::mcv_hit(root.cast(), cq.eq[i].cast_mut(), relid as i64)? != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn card_rel_apply(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    view: *const SiftCardStatsView,
    cq: &mut CardQueryBuf,
) -> Result<bool, SiftError> {
    // SAFETY: `view` is null-checked.
    let Some(sv) = (unsafe { view.as_ref() }) else {
        return Ok(false);
    };
    if sv.rows_from_pg {
        return Ok(false);
    }
    let q = cq.as_query();
    let mut est = zero_card_est();
    card_estimate_rs(view, &raw const q, &raw mut est)?;
    if est.confidence < SIFT_AGG_CARD_TRUST || pg_counted(root, rel, cq, &est)? {
        return Ok(false);
    }
    let rest_sel = if !cq.rest.is_null() {
        let sa =
            pg_leaf::clauselist_selectivity(root.cast(), cq.rest, 0, 0, core::ptr::null_mut())?;
        sa
    } else {
        1.0
    };
    let mut est_rows = (est.est_rows * rest_sel).round().max(1.0);
    let ub = backend::sift_range::unique_rows(rel)?;
    if ub.bounded != 0 {
        est_rows = est_rows.min((ub.rows as f64).round().max(1.0));
    }
    let ri = query::rel_info(rel.cast());
    if !card_rel_should_apply(
        est.confidence,
        est.exact_zero,
        ri.tuples,
        cq.npreds as u32,
        ri.rows,
        est_rows,
    ) {
        return Ok(false);
    }
    query::node_fields::set_rows(rel.cast(), est_rows);
    Ok(true)
}

pub(super) fn card_rel_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    view: *const SiftCardStatsView,
) -> Result<bool, SiftError> {
    // SAFETY: `view` is null-checked.
    let Some(sv) = (unsafe { view.as_ref() }) else {
        return Ok(false);
    };
    if sv.rows_from_pg || may_leak(root, rel)? {
        return Ok(false);
    }
    let ri = query::rel_info(rel.cast());
    let rli = query::rel_lists(rel.cast());
    let clauses = if !ix.is_null() {
        let ii = query::index_info(ix.cast_mut().cast());
        if !ii.predicate.is_null() && (ii.flags & 2) != 0 {
            ii.restrictions
        } else {
            rli.restrictions
        }
    } else {
        rli.restrictions
    };
    let mut cq = build_card_query(clauses, ri.relid as u32, ix)?;
    let applied = card_rel_apply(root, rel, view, &mut cq);
    let _ = pg_list_free(cq.rest.cast());
    applied
}

fn or_clause_kept(
    or_expr: *const c_void,
    relid: u32,
    ix: *const sift_abi::HostIndexOptInfo,
    view: *const SiftCardStatsView,
    out_kept: &mut [bool],
) -> Result<bool, SiftError> {
    let mi = query::node_fields::boolean_expr(or_expr.cast_mut());
    let arms = mi.args;
    if arms.is_null() {
        return Ok(false);
    }
    out_kept.fill(false);
    let mut arm_kept = vec![false; out_kept.len()];
    for i in 0..list_len(arms) {
        let arm = list_nth(arms, i);
        let mut aq = CardQueryBuf::new(4);
        if node_tag(arm) == TAG_BOOLEXPR {
            let bmi = query::node_fields::boolean_expr(arm);
            if bmi.kind == AND_EXPR {
                for j in 0..list_len(bmi.args) {
                    let _ = card_expr_pred(&mut aq, list_nth(bmi.args, j), relid, ix)?;
                }
            } else {
                let _ = card_expr_pred(&mut aq, arm, relid, ix)?;
            }
        } else {
            let _ = card_expr_pred(&mut aq, arm, relid, ix)?;
        }
        if aq.npreds == 0 {
            return Ok(false);
        }
        let q = aq.as_query();
        card_sample_kept_rs(view, &raw const q, arm_kept.as_mut_ptr())?;
        for (dst, &src) in out_kept.iter_mut().zip(arm_kept.iter()) {
            *dst |= src;
        }
    }
    Ok(true)
}

pub fn card_prune_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    view: *const SiftCardStatsView,
    clauses: *mut sift_abi::PgList,
) -> Result<(f64, *mut c_void), SiftError> {
    // SAFETY: `view` is null-checked.
    let Some(sv) = (unsafe { view.as_ref() }) else {
        return Ok((-1.0, clauses.cast()));
    };
    if (sv.n_sample == 0 && sv.total_granules == 0) || may_leak(root, rel)? {
        return Ok((-1.0, clauses.cast()));
    }
    let ri_info = query::rel_info(rel.cast());
    let relid = ri_info.relid as u32;

    let mut plain: *mut c_void = ptr::null_mut();
    let mut ors: *mut c_void = ptr::null_mut();
    for i in 0..list_len(clauses.cast()) {
        let ri = list_nth(clauses.cast(), i);
        let rii = query::restrict_info(ri);
        let is_or = node_tag(rii.clause) == TAG_BOOLEXPR && {
            let bmi = query::node_fields::boolean_expr(rii.clause);
            bmi.kind == OR_EXPR
        };
        if is_or {
            ors = pg_lappend(ors, ri)?;
        } else {
            plain = pg_lappend(plain, ri)?;
        }
    }
    if ors.is_null() {
        let _ = pg_list_free(plain.cast());
        let mut cq = build_card_query(clauses, relid, ix)?;
        let q = cq.as_query();
        let mut est = zero_card_est();
        card_estimate_rs(view, &raw const q, &raw mut est)?;
        return Ok((
            if est.g_total > 0.0 {
                est.g_eff / est.g_total
            } else {
                -1.0
            },
            cq.rest,
        ));
    }
    if sv.n_sample == 0 {
        let _ = pg_list_free(plain.cast());
        let _ = pg_list_free(ors.cast());
        return Ok((-1.0, clauses.cast()));
    }
    let ns = sv.n_sample as usize;
    let mut kept = vec![true; ns];
    let mut or_kept = vec![false; ns];
    let mut cq = build_card_query(plain.cast(), relid, ix)?;
    if cq.npreds > 0 {
        let q = cq.as_query();
        card_sample_kept_rs(view, &raw const q, kept.as_mut_ptr())?;
    }
    let mut rest = cq.rest;
    for i in 0..list_len(ors) {
        let ri = list_nth(ors, i);
        let rii = query::restrict_info(ri);
        if or_clause_kept(rii.clause, relid, ix, view, &mut or_kept)? {
            for (k, &ok) in kept.iter_mut().zip(or_kept.iter()) {
                *k &= ok;
            }
        } else {
            rest = pg_lappend(rest, ri)?;
        }
    }
    let (mut wsurv, mut wall) = (0.0f64, 0.0f64);
    // SAFETY: `sv.sample` holds `ns` readable `SiftSampleGranule`.
    let samples = unsafe { slice::from_raw_parts(sv.sample, ns) };
    for (g, samp) in samples.iter().enumerate() {
        let w = samp.weight as f64;
        if kept[g] {
            wsurv += w;
        }
        wall += w;
    }
    let _ = pg_list_free(plain.cast());
    let _ = pg_list_free(ors.cast());
    Ok((if wall > 0.0 { wsurv / wall } else { -1.0 }, rest))
}

pub fn card_shape_prune_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    view: *const SiftCardStatsView,
    clauses: *mut sift_abi::PgList,
) -> Result<(f64, *mut c_void), SiftError> {
    let mut share = 1.0f64;
    let mut others: *mut c_void = ptr::null_mut();
    let leak = may_leak(root, rel)?;
    let rel_i = query::rel_info(rel.cast());
    let relid = rel_i.relid as u32;

    for i in 0..list_len(clauses.cast()) {
        let ri = list_nth(clauses.cast(), i);
        let mut matched_ov: Option<f64> = None;
        if !view.is_null() && !leak {
            // SAFETY: `view` is non-null.
            let sv = unsafe { &*view };
            let rii = query::restrict_info(ri);
            let cl = rii.clause;
            if node_tag(cl) == TAG_OPEXPR {
                let oi = query::tail::op_func_info(cl);
                if list_len(oi.args) == 2
                    && ordering_op_rs(oi.op_or_result_type as u32)?
                    && bms_membership(rii.clause_relids) == BMS_SINGLETON
                {
                    let a0 = int_order_kept(list_nth(oi.args, 0))?;
                    let side = if node_tag(a0) == TAG_VAR { 0 } else { 1 };
                    let vnode = if side == 0 {
                        a0
                    } else {
                        int_order_kept(list_nth(oi.args, 1))?
                    };
                    let leaf = leaf_of(ix, relid, vnode)?;
                    if leaf >= 0
                        && pg_leaf::ast_has_vars(list_nth(oi.args, 1 - side))? == 0
                        && let Some(cs) = super::cost::leaf_stats(sv, leaf)?
                        && (cs.flags & SIFT_CSTAT_HAS_RANGE) != 0
                    {
                        matched_ov = Some(cs.zone_overlap_ratio);
                    }
                }
            }
        }
        if let Some(ov) = matched_ov {
            let sa = pg_leaf::clause_selectivity(root.cast(), ri, 0, 0, core::ptr::null_mut())?;
            // SAFETY: `view` was verified non-null when `matched_ov` was set.
            let tg = unsafe { (*view).total_granules } as f64;
            share *= card_shape_prune_factor(sa, ov, tg);
        } else {
            others = pg_lappend(others, ri)?;
        }
    }
    Ok((share, others))
}

pub fn card_undecided_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    view: *const SiftCardStatsView,
) -> Result<Option<Vec<f64>>, SiftError> {
    // SAFETY: `view` is null-checked.
    let Some(sv) = (unsafe { view.as_ref() }) else {
        return Ok(None);
    };
    if sv.n_sample == 0 || may_leak(root, rel)? {
        return Ok(None);
    }
    let ri = query::rel_info(rel.cast());
    let relid = ri.relid as u32;
    let rli = query::rel_lists(rel.cast());
    let mut cq = build_card_query(rli.restrictions, relid, ix)?;
    let q = cq.as_query();
    let mut est = zero_card_est();
    card_estimate_rs(view, &raw const q, &raw mut est)?;
    let ncols = sv.ncols as usize;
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
    let ex = backend::core_ops::clause_vars(cq.rest.cast())?;
    let vars = ex.0;
    let actual = ex.1;
    for i in 0..list_len(vars) {
        let leaf = leaf_of(ix, relid, list_nth(vars, i))?;
        if leaf >= 0 && (leaf as usize) < ncols {
            keep[leaf as usize] = 1.0;
        }
    }
    let _ = pg_list_free(vars.cast());
    let _ = pg_list_free(actual.cast());
    let _ = pg_list_free(cq.rest.cast());
    Ok(Some(keep))
}

fn card_apply_rel(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
) -> Result<(), SiftError> {
    let gf = query::guc_flags();
    let enable_agg = (gf.flags & (1 << 0)) != 0;
    let enable_col = (gf.flags & (1 << 6)) != 0;
    let ri = query::rel_info(rel.cast());
    if (!enable_agg && !enable_col) || ri.kind != RELOPT_BASEREL || may_leak(root, rel)? {
        return Ok(());
    }
    let ub = backend::sift_range::unique_relation(root, rel, ri.tuples)?;
    if ub != 0 {
        return Ok(());
    }
    let cat = query::catalog_oids();
    let col_am = cat.col_am as u32;
    let rli = query::rel_lists(rel.cast());
    let baserestrict = rli.restrictions;
    let relid = ri.relid as u32;
    let tuples = ri.tuples;
    let ixlist = ri.indexes;
    for i in 0..list_len(ixlist) {
        let ix = list_nth(ixlist, i);
        let ii = query::index_info(ix);
        let hyp = (ii.flags & 1) != 0;
        let pred_ok = (ii.flags & 2) != 0;
        if (ii.am as u32) != col_am || hyp || (!ii.predicate.is_null() && !pred_ok) {
            continue;
        }
        let clauses = if !ii.predicate.is_null() {
            ii.restrictions
        } else {
            baserestrict
        };
        let mut cq = build_card_query(clauses, relid, ix.cast())?;
        let mut applied = false;
        if cq.npreds > 0 || !ii.predicate.is_null() || tuples == 0.0 {
            let va = backend::sift_range::relation_cardinality(ii.oid, 0)?;
            applied = card_rel_apply(root, rel, va.cast(), &mut cq)?;
        }
        let _ = pg_list_free(cq.rest.cast());
        if applied {
            return Ok(());
        }
    }
    Ok(())
}

pub(super) fn rel_paths_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    rti: u32,
    rte: *mut c_void,
) -> Result<(), SiftError> {
    let rti_info = query::rte_info(rte);
    if (rti_info.flags & 1) != 0 {
        return Ok(());
    }
    card_apply_rel(root, rel)?;
    range_join_rows_rs(root, rel)?;
    backend::sift_range::index_paths::add_relation_paths(root.cast(), rel, rte, rti as u64)?;
    Ok(())
}

pub(super) fn export_const_array_len(e: *mut c_void) -> Result<u64, SiftError> {
    Ok(const_array_len_rs(e)? as u64)
}

pub(super) fn export_card_query(
    cl: *mut c_void,
    ix: *mut sift_abi::HostIndexOptInfo,
    o: *mut c_void,
    ri: u32,
) -> Result<(), SiftError> {
    let cq = build_card_query(cl.cast(), ri, ix)?;
    fill_c_card_query(&cq, o)
}
