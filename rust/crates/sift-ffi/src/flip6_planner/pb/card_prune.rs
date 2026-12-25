//! Split from `pb/card.rs`: cardinality application, granule pruning,
//! shape pruning, undecided columns, and `sift_agg_rel_paths`.

use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_cost::card_stats::CARD_MAX_PREDS;
use sift_cost::{card_rel_should_apply, card_shape_prune_factor};
use sift_host::SiftError;

use crate::agg_plan_ffi::cost::{SiftCardEst, SiftCardStatsView};

use super::card::{
    CardQueryBuf, build_card_query, card_expr_pred, const_array_len_rs, fill_c_card_query,
    int_order_kept, leaf_of, may_leak,
};
use super::core_bridge::{card_estimate_rs, card_sample_kept_rs};
use super::price::ordering_op_rs;
use super::range::range_join_rows_rs;
use super::{
    PB_CALL_CARD_GROUPS, PB_CALL_CARD_QUERY, PB_CALL_CARD_REL, PB_CALL_CONST_ARRAY_LEN,
    PB_CALL_REL_PATHS, PBO_EXPR_EXTRACT, PBO_SELECTIVITY, PBO_SIFT_PLAN_CALL, PBO_STATS,
    PBQ_CATALOG_OIDS, PBQ_GUC_FLAGS, PBQ_INDEX_INFO, PBQ_MISC_NODE_INFO, PBQ_NODE_SET_PTR,
    PBQ_OP_FUNC_INFO, PBQ_REL_INFO, PBQ_REL_LISTS, PBQ_RESTRICT_INFO, PBQ_RTE_INFO, SiftPbLeafArgs,
    TAG_BOOLEXPR, TAG_OPEXPR, TAG_VAR, bms_membership, list_len, list_nth, node_tag, pb_op, pb_q,
    pg_lappend, pg_list_free, pg_pred,
};

const SIFT_AGG_CARD_TRUST: f64 = 0.5;
const SIFT_CSTAT_HAS_RANGE: u16 = 1 << 0;
const AND_EXPR: u64 = 0;
const OR_EXPR: u64 = 1;
const BMS_SINGLETON: u64 = 1;
const RELOPT_BASEREL: u64 = 0;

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
    root: *mut c_void,
    rel: *const c_void,
    cq: &CardQueryBuf,
    est: &SiftCardEst,
) -> Result<bool, SiftError> {
    let ri = super::pb_q1(PBQ_REL_INFO, rel.cast_mut());
    let relid = ri.u[1];
    for i in 0..cq.npreds {
        if !est.shared[i] || cq.eq[i].is_null() {
            continue;
        }
        let mut sa = SiftPbLeafArgs::default();
        sa.u[0] = 0; // check MCV match for eq[i]
        sa.p[0] = root;
        sa.p[1] = cq.eq[i].cast_mut();
        sa.u[1] = relid;
        pb_op(PBO_STATS, &mut sa)?;
        if sa.u[0] != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn card_rel_apply(
    root: *mut c_void,
    rel: *mut c_void,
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
        let mut sa = SiftPbLeafArgs::default();
        sa.u[0] = 1; // clauselist_selectivity(root, cq.rest, 0, JOIN_INNER, NULL)
        sa.p[0] = root;
        sa.p[1] = cq.rest;
        sa.i[0] = 0;
        pb_op(PBO_SELECTIVITY, &mut sa)?;
        sa.d[0]
    } else {
        1.0
    };
    let mut est_rows = (est.est_rows * rest_sel).round().max(1.0);
    let ub = super::pb_op1(PBO_SIFT_PLAN_CALL, 32, rel)?;
    if ub.u[0] != 0 {
        est_rows = est_rows.min((ub.u[1] as f64).round().max(1.0));
    }
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    if !card_rel_should_apply(
        est.confidence,
        est.exact_zero,
        ri.d[0],
        cq.npreds as u32,
        ri.d[1],
        est_rows,
    ) {
        return Ok(false);
    }
    let mut sr = SiftPbLeafArgs::default();
    sr.u[0] = 2; // rel->rows = est_rows
    sr.p[0] = rel;
    sr.d[0] = est_rows;
    pb_q(PBQ_NODE_SET_PTR, &mut sr);
    Ok(true)
}

fn card_rel_rs(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    view: *const SiftCardStatsView,
) -> Result<bool, SiftError> {
    // SAFETY: `view` is null-checked.
    let Some(sv) = (unsafe { view.as_ref() }) else {
        return Ok(false);
    };
    if sv.rows_from_pg || may_leak(root, rel)? {
        return Ok(false);
    }
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let rli = super::pb_q1(super::PBQ_REL_LISTS, rel);
    let clauses = if !ix.is_null() {
        let ii = super::pb_q1(PBQ_INDEX_INFO, ix.cast_mut());
        if !ii.p[0].is_null() && (ii.u[3] & 2) != 0 {
            ii.p[1]
        } else {
            rli.p[0]
        }
    } else {
        rli.p[0]
    };
    let mut cq = build_card_query(clauses, ri.u[1] as u32, ix)?;
    let applied = card_rel_apply(root, rel, view, &mut cq);
    let _ = pg_list_free(cq.rest);
    applied
}

fn or_clause_kept(
    or_expr: *const c_void,
    relid: u32,
    ix: *const c_void,
    view: *const SiftCardStatsView,
    out_kept: &mut [bool],
) -> Result<bool, SiftError> {
    let mi = super::pb_q_sub(PBQ_MISC_NODE_INFO, or_expr.cast_mut(), 12);
    let arms = mi.p[0];
    if arms.is_null() {
        return Ok(false);
    }
    out_kept.fill(false);
    let mut arm_kept = vec![false; out_kept.len()];
    for i in 0..list_len(arms) {
        let arm = list_nth(arms, i);
        let mut aq = CardQueryBuf::new(4);
        if node_tag(arm) == TAG_BOOLEXPR {
            let bmi = super::pb_q_sub(PBQ_MISC_NODE_INFO, arm, 12);
            if bmi.u[0] == AND_EXPR {
                for j in 0..list_len(bmi.p[0]) {
                    let _ = card_expr_pred(&mut aq, list_nth(bmi.p[0], j), relid, ix)?;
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

pub(crate) fn card_prune_rs(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    view: *const SiftCardStatsView,
    clauses: *mut c_void,
) -> Result<(f64, *mut c_void), SiftError> {
    // SAFETY: `view` is null-checked.
    let Some(sv) = (unsafe { view.as_ref() }) else {
        return Ok((-1.0, clauses));
    };
    if (sv.n_sample == 0 && sv.total_granules == 0) || may_leak(root, rel)? {
        return Ok((-1.0, clauses));
    }
    let ri_info = super::pb_q1(PBQ_REL_INFO, rel);
    let relid = ri_info.u[1] as u32;

    let mut plain: *mut c_void = ptr::null_mut();
    let mut ors: *mut c_void = ptr::null_mut();
    for i in 0..list_len(clauses) {
        let ri = list_nth(clauses, i);
        let rii = super::pb_q1(PBQ_RESTRICT_INFO, ri);
        let is_or = node_tag(rii.p[0]) == TAG_BOOLEXPR && {
            let bmi = super::pb_q_sub(PBQ_MISC_NODE_INFO, rii.p[0], 12);
            bmi.u[0] == OR_EXPR
        };
        if is_or {
            ors = pg_lappend(ors, ri)?;
        } else {
            plain = pg_lappend(plain, ri)?;
        }
    }
    if ors.is_null() {
        let _ = pg_list_free(plain);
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
        let _ = pg_list_free(plain);
        let _ = pg_list_free(ors);
        return Ok((-1.0, clauses));
    }
    let ns = sv.n_sample as usize;
    let mut kept = vec![true; ns];
    let mut or_kept = vec![false; ns];
    let mut cq = build_card_query(plain, relid, ix)?;
    if cq.npreds > 0 {
        let q = cq.as_query();
        card_sample_kept_rs(view, &raw const q, kept.as_mut_ptr())?;
    }
    let mut rest = cq.rest;
    for i in 0..list_len(ors) {
        let ri = list_nth(ors, i);
        let rii = super::pb_q1(PBQ_RESTRICT_INFO, ri);
        if or_clause_kept(rii.p[0], relid, ix, view, &mut or_kept)? {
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
    let _ = pg_list_free(plain);
    let _ = pg_list_free(ors);
    Ok((if wall > 0.0 { wsurv / wall } else { -1.0 }, rest))
}

pub(crate) fn card_shape_prune_rs(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    view: *const SiftCardStatsView,
    clauses: *mut c_void,
) -> Result<(f64, *mut c_void), SiftError> {
    let mut share = 1.0f64;
    let mut others: *mut c_void = ptr::null_mut();
    let leak = may_leak(root, rel)?;
    let rel_i = super::pb_q1(PBQ_REL_INFO, rel);
    let relid = rel_i.u[1] as u32;

    for i in 0..list_len(clauses) {
        let ri = list_nth(clauses, i);
        let mut matched_ov: Option<f64> = None;
        if !view.is_null() && !leak {
            // SAFETY: `view` is non-null.
            let sv = unsafe { &*view };
            let rii = super::pb_q1(PBQ_RESTRICT_INFO, ri);
            let cl = rii.p[0];
            if node_tag(cl) == TAG_OPEXPR {
                let oi = super::pb_q1(PBQ_OP_FUNC_INFO, cl);
                if list_len(oi.p[0]) == 2
                    && ordering_op_rs(oi.u[0] as u32)?
                    && bms_membership(rii.p[2]) == BMS_SINGLETON
                {
                    let a0 = int_order_kept(list_nth(oi.p[0], 0))?;
                    let side = if node_tag(a0) == TAG_VAR { 0 } else { 1 };
                    let vnode = if side == 0 {
                        a0
                    } else {
                        int_order_kept(list_nth(oi.p[0], 1))?
                    };
                    let leaf = leaf_of(ix, relid, vnode)?;
                    if leaf >= 0
                        && (leaf as u32) < sv.ncols
                        && !sv.cols.is_null()
                        && !pg_pred(1, list_nth(oi.p[0], 1 - side), ptr::null(), 0)?
                    {
                        // SAFETY: `leaf < sv.ncols`.
                        let cs = unsafe { &*sv.cols.add(leaf as usize) };
                        if (cs.flags & SIFT_CSTAT_HAS_RANGE) != 0 {
                            matched_ov = Some(cs.zone_overlap_ratio);
                        }
                    }
                }
            }
        }
        if let Some(ov) = matched_ov {
            let sa = super::pb_op2(PBO_SELECTIVITY, 4, root, ri)?;
            // SAFETY: `view` was verified non-null when `matched_ov` was set.
            let tg = unsafe { (*view).total_granules } as f64;
            share *= card_shape_prune_factor(sa.d[0], ov, tg);
        } else {
            others = pg_lappend(others, ri)?;
        }
    }
    Ok((share, others))
}

pub(crate) fn card_undecided_rs(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    view: *const SiftCardStatsView,
) -> Result<Option<Vec<f64>>, SiftError> {
    // SAFETY: `view` is null-checked.
    let Some(sv) = (unsafe { view.as_ref() }) else {
        return Ok(None);
    };
    if sv.n_sample == 0 || may_leak(root, rel)? {
        return Ok(None);
    }
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let relid = ri.u[1] as u32;
    let rli = super::pb_q1(super::PBQ_REL_LISTS, rel);
    let mut cq = build_card_query(rli.p[0], relid, ix)?;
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
    let ex = super::pb_op1(PBO_EXPR_EXTRACT, 4, cq.rest)?;
    let vars = ex.p[0];
    let actual = ex.p[1];
    for i in 0..list_len(vars) {
        let leaf = leaf_of(ix, relid, list_nth(vars, i))?;
        if leaf >= 0 && (leaf as usize) < ncols {
            keep[leaf as usize] = 1.0;
        }
    }
    let _ = pg_list_free(vars);
    let _ = pg_list_free(actual);
    let _ = pg_list_free(cq.rest);
    Ok(Some(keep))
}

fn card_apply_rel(root: *mut c_void, rel: *mut c_void) -> Result<(), SiftError> {
    let gf = super::pb_q0(PBQ_GUC_FLAGS);
    let enable_agg = (gf.u[0] & (1 << 0)) != 0;
    let enable_col = (gf.u[0] & (1 << 6)) != 0;
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    if (!enable_agg && !enable_col) || ri.u[0] != RELOPT_BASEREL || may_leak(root, rel)? {
        return Ok(());
    }
    let mut ub = SiftPbLeafArgs::default();
    ub.u[0] = 33; // sift_rel_unique_bound(root, rel) || (tuples > 0 && sift_agg_rel_unique_in_bound)
    ub.p[0] = root;
    ub.p[1] = rel;
    ub.d[0] = ri.d[0];
    pb_op(PBO_SIFT_PLAN_CALL, &mut ub)?;
    if ub.u[0] != 0 {
        return Ok(());
    }
    let cat = super::pb_q0(super::PBQ_CATALOG_OIDS);
    let col_am = cat.u[0] as u32;
    let rli = super::pb_q1(super::PBQ_REL_LISTS, rel);
    let baserestrict = rli.p[0];
    let relid = ri.u[1] as u32;
    let tuples = ri.d[0];
    let ixlist = ri.p[4];
    for i in 0..list_len(ixlist) {
        let ix = list_nth(ixlist, i);
        let ii = super::pb_q1(PBQ_INDEX_INFO, ix);
        let hyp = (ii.u[3] & 1) != 0;
        let pred_ok = (ii.u[3] & 2) != 0;
        if (ii.u[1] as u32) != col_am || hyp || (!ii.p[0].is_null() && !pred_ok) {
            continue;
        }
        let clauses = if !ii.p[0].is_null() {
            ii.p[1]
        } else {
            baserestrict
        };
        let mut cq = build_card_query(clauses, relid, ix)?;
        let mut applied = false;
        if cq.npreds > 0 || !ii.p[0].is_null() || tuples == 0.0 {
            let mut va = SiftPbLeafArgs::default();
            va.u[0] = 34; // sift_agg_rel_card_view(ix->indexoid, false)
            va.u[1] = ii.u[0];
            va.u[2] = 0;
            pb_op(PBO_SIFT_PLAN_CALL, &mut va)?;
            applied = card_rel_apply(root, rel, va.p[0].cast(), &mut cq)?;
        }
        let _ = pg_list_free(cq.rest);
        if applied {
            return Ok(());
        }
    }
    Ok(())
}

fn rel_paths_rs(
    root: *mut c_void,
    rel: *mut c_void,
    rti: u32,
    rte: *mut c_void,
) -> Result<(), SiftError> {
    let rti_info = super::pb_q1(PBQ_RTE_INFO, rte);
    if (rti_info.u[2] & 1) != 0 {
        return Ok(());
    }
    card_apply_rel(root, rel)?;
    range_join_rows_rs(root, rel)?;
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 35; // sift_agg_sip_rel_paths + sift_agg_col_scan_rel_paths
    ca.p[0] = root;
    ca.p[1] = rel;
    ca.p[2] = rte;
    ca.u[1] = rti as u64;
    pb_op(PBO_SIFT_PLAN_CALL, &mut ca)
}

pub(crate) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match op {
        PB_CALL_CONST_ARRAY_LEN => {
            a.u[0] = const_array_len_rs(a.p[0])? as u64;
            Ok(())
        }
        PB_CALL_CARD_QUERY => {
            let cq = build_card_query(a.p[0], a.u[0] as u32, a.p[1])?;
            fill_c_card_query(&cq, a.p[2])
        }
        PB_CALL_CARD_REL => {
            a.u[0] = u64::from(card_rel_rs(a.p[0], a.p[1], a.p[2], a.p[3].cast())?);
            Ok(())
        }
        PB_CALL_CARD_GROUPS => {
            a.d[0] = super::card_groups::card_groups_rs(
                a.p[0],
                a.p[1],
                a.p[2],
                a.p[3].cast(),
                a.p[4],
                a.d[0],
            )?;
            Ok(())
        }
        PB_CALL_REL_PATHS => rel_paths_rs(a.p[0], a.p[1], a.u[0] as u32, a.p[2]),
        _ => Err(SiftError::InvalidParam {
            msg: format!("unknown card op {op}"),
        }),
    }
}
