//! Split from `pb/cost.rs`: key-share, off-key selectivity/pruning,
//! integer stat spans, and cost call dispatcher.

use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::{INT4OID, INT8OID};

use sift_host::SiftError;

use super::card::const_array_len_rs;
use super::cost::{
    card_group_estimate_rs, card_leaf_rs, cte_root_rs, group_spill_cost_rs, lookup_keys_guess_rs,
    lookups_guess_rs,
};
use super::cost_scan::dispatch_scan;
use super::price::{index_prune_rs, lead_heap_att_rs};
use super::{
    PB_CALL_BASE_LEAD_ATT, PB_CALL_CARD_GROUP_EST, PB_CALL_CARD_LEAF, PB_CALL_CTE_ROOT,
    PB_CALL_GROUP_SPILL_COST, PB_CALL_JOIN_KEY_SHARE, PB_CALL_LOOKUP_KEYS_GUESS,
    PB_CALL_LOOKUPS_GUESS, PB_CALL_OFF_KEY_SEL, PB_CALL_STAT_INT_SPAN, PBO_EXPR_EXTRACT,
    PBO_SELECTIVITY, PBO_SIFT_PLAN_CALL, PBO_STATS, PBQ_CONST_INFO, PBQ_LIST_SET_NTH,
    PBQ_MISC_NODE_INFO, PBQ_OP_FUNC_INFO, PBQ_PLANNER_INFO, PBQ_PLANNER_REL, PBQ_PLANNER_RT,
    PBQ_QUERY_INFO, PBQ_QUERY_LISTS, PBQ_REL_INFO, PBQ_REL_LISTS, PBQ_RESTRICT_INFO, PBQ_RTE_INFO,
    PBQ_TLE_INFO, PBQ_VAR_INFO, SiftPbLeafArgs, TAG_CONST, TAG_OPEXPR, TAG_RELABEL, TAG_SAOP,
    TAG_VAR, bms_is_member, bms_next_member, list_len, list_member_ptr, list_nth, node_tag, pb_op,
    pb_q, pg_cat_oid, pg_copy_object, pg_lappend,
};

const F_EQSEL: u64 = 101;
const RELOPT_BASEREL: u64 = 0;
const RELOPT_JOINREL: u64 = 1;
const RTE_SUBQUERY: u64 = 1;
const RTE_CTE: u64 = 6;
const LIMIT_OPTION_COUNT: u64 = 0;
const FIRST_LOW_INVALID_HEAP_ATT: i32 = -7;

// ============================================================================
// 4. Key-Share & Stat Span Helpers
// ============================================================================

fn plain_var(mut n: *const c_void) -> *const c_void {
    while !n.is_null() && node_tag(n) == TAG_RELABEL {
        let mi = super::pb_q_sub(PBQ_MISC_NODE_INFO, n.cast_mut(), 16);
        n = mi.p[0];
    }
    if !n.is_null() && node_tag(n) == TAG_VAR {
        let vi = super::pb_q1(PBQ_VAR_INFO, n.cast_mut());
        if vi.u[2] == 0 {
            return n;
        }
    }
    ptr::null()
}

fn same_var(n: *const c_void, vno: u32, vatt: i16) -> bool {
    let a = plain_var(n);
    if a.is_null() {
        return false;
    }
    let vi = super::pb_q1(PBQ_VAR_INFO, a.cast_mut());
    vi.u[0] as u32 == vno && vi.i[0] as i16 == vatt
}

fn const_keys_clause(
    ri: *const c_void,
    vno: u32,
    vatt: i16,
) -> Result<Option<(*mut c_void, f64)>, SiftError> {
    let rii = super::pb_q1(PBQ_RESTRICT_INFO, ri.cast_mut());
    let c = rii.p[0];
    let tag = node_tag(c);
    let mut keys = 0.0;
    if tag == TAG_OPEXPR {
        let oi = super::pb_q1(PBQ_OP_FUNC_INFO, c);
        if list_len(oi.p[0]) == 2
            && pg_cat_oid(1, oi.u[0], 0, 0, 0)? == F_EQSEL
            && same_var(list_nth(oi.p[0], 0), vno, vatt)
            && node_tag(list_nth(oi.p[0], 1)) == TAG_CONST
        {
            let ci = super::pb_q1(PBQ_CONST_INFO, list_nth(oi.p[0], 1));
            if ci.u[1] == 0 {
                keys = 1.0;
            }
        }
    } else if tag == TAG_SAOP {
        let oi = super::pb_q1(PBQ_OP_FUNC_INFO, c);
        if oi.u[3] != 0
            && pg_cat_oid(1, oi.u[0], 0, 0, 0)? == F_EQSEL
            && same_var(list_nth(oi.p[0], 0), vno, vatt)
        {
            keys = const_array_len_rs(list_nth(oi.p[0], 1))? as f64;
        }
    }
    Ok(if keys > 0.0 { Some((c, keys)) } else { None })
}

fn cte_keys_clause(
    root: *mut c_void,
    dim: *mut c_void,
    resno: i16,
    fvar: *const c_void,
) -> Result<Option<(*mut c_void, f64)>, SiftError> {
    let dri = super::pb_q1(PBQ_REL_INFO, dim);
    if dri.u[0] != RELOPT_BASEREL {
        return Ok(None);
    }
    let rta = super::pb_q_sub(PBQ_PLANNER_RT, root, dri.u[1]);
    let rti = super::pb_q1(PBQ_RTE_INFO, rta.p[0]);
    if rti.u[0] != RTE_CTE {
        return Ok(None);
    }
    let body = cte_root_rs(root, rta.p[0]);
    if body.is_null() {
        return Ok(None);
    }
    let bpi = super::pb_q1(PBQ_PLANNER_INFO, body);
    let ql = super::pb_q1(PBQ_QUERY_LISTS, bpi.p[0]);
    if !ql.p[7].is_null() {
        return Ok(None);
    }
    let mut ex = SiftPbLeafArgs::default();
    ex.u[0] = 16; // get_tle_by_resno
    ex.p[0] = ql.p[0];
    ex.i[0] = resno as i64;
    pb_op(PBO_EXPR_EXTRACT, &mut ex)?;
    if ex.p[0].is_null() {
        return Ok(None);
    }
    let ti = super::pb_q1(PBQ_TLE_INFO, ex.p[0]);
    let v = plain_var(ti.p[0]);
    if v.is_null() {
        return Ok(None);
    }
    let (mut vi, mut fvi) = (SiftPbLeafArgs::default(), SiftPbLeafArgs::default());
    vi.p[0] = v.cast_mut();
    fvi.p[0] = fvar.cast_mut();
    pb_q(PBQ_VAR_INFO, &mut vi);
    pb_q(PBQ_VAR_INFO, &mut fvi);
    if vi.u[0] as i64 >= bpi.i[0] || vi.u[1] != fvi.u[1] {
        return Ok(None);
    }
    let pr = super::pb_q_i0(PBQ_PLANNER_REL, body, vi.u[0] as i64);
    if pr.p[0].is_null() {
        return Ok(None);
    }
    let brli = super::pb_q1(PBQ_REL_LISTS, pr.p[0]);
    for i in 0..list_len(brli.p[0]) {
        if let Some((cl, keys)) =
            const_keys_clause(list_nth(brli.p[0], i), vi.u[0] as u32, vi.i[0] as i16)?
        {
            let copy = pg_copy_object(cl)?;
            let oi = super::pb_q1(PBQ_OP_FUNC_INFO, copy);
            let fcopy = pg_copy_object(fvar)?;
            let mut sn = SiftPbLeafArgs::default();
            sn.p[0] = oi.p[0];
            sn.i[0] = 0;
            sn.p[1] = fcopy;
            pb_q(super::PBQ_LIST_SET_NTH, &mut sn);
            return Ok(Some((copy, keys)));
        }
    }
    Ok(None)
}

fn subquery_limit(root: *mut c_void, rel: *const c_void) -> f64 {
    if rel.is_null() {
        return -1.0;
    }
    let ri = super::pb_q1(PBQ_REL_INFO, rel.cast_mut());
    if ri.u[0] == RELOPT_JOINREL {
        let mut best = -1.0f64;
        let mut r = -1;
        loop {
            r = bms_next_member(ri.p[0], r);
            if r < 0 {
                break;
            }
            let pr = super::pb_q_i0(PBQ_PLANNER_REL, root, r as i64);
            let sub_lim = subquery_limit(root, pr.p[0]);
            if sub_lim >= 0.0 && (best < 0.0 || sub_lim < best) {
                best = sub_lim;
            }
        }
        return best;
    }
    if ri.u[0] != RELOPT_BASEREL {
        return -1.0;
    }
    let rta = super::pb_q_sub(PBQ_PLANNER_RT, root, ri.u[1]);
    let rti = super::pb_q1(PBQ_RTE_INFO, rta.p[0]);
    let rli = super::pb_q1(PBQ_REL_LISTS, rel.cast_mut());
    let sub = if rti.u[0] == RTE_SUBQUERY {
        rli.p[3]
    } else if rti.u[0] == RTE_CTE {
        cte_root_rs(root, rta.p[0])
    } else {
        ptr::null_mut()
    };
    if sub.is_null() {
        return -1.0;
    }
    let spi = super::pb_q1(PBQ_PLANNER_INFO, sub);
    let qi = super::pb_q1(PBQ_QUERY_INFO, spi.p[0]);
    if qi.u[2] != LIMIT_OPTION_COUNT || qi.p[1].is_null() || node_tag(qi.p[1]) != TAG_CONST {
        return -1.0;
    }
    let ci = super::pb_q1(PBQ_CONST_INFO, qi.p[1]);
    if ci.u[1] != 0 || (ci.u[0] as u32 != INT8OID && ci.u[0] as u32 != INT4OID) {
        return -1.0;
    }
    if ci.i[0] >= 0 { ci.i[0] as f64 } else { -1.0 }
}

fn join_key_share_rs(
    root: *mut c_void,
    fact: *mut c_void,
    lead: i16,
    fvar: *const c_void,
    dim: *mut c_void,
    dvar: *const c_void,
) -> Result<(f64, f64), SiftError> {
    let (mut fvi, mut dvi) = (SiftPbLeafArgs::default(), SiftPbLeafArgs::default());
    fvi.p[0] = fvar.cast_mut();
    dvi.p[0] = dvar.cast_mut();
    pb_q(PBQ_VAR_INFO, &mut fvi);
    pb_q(PBQ_VAR_INFO, &mut dvi);
    if lead == 0 || fvi.i[0] as i16 != lead {
        return Ok((1.0, 0.0));
    }
    let fri = super::pb_q1(PBQ_REL_INFO, fact);
    if let Some((cl, keys)) = cte_keys_clause(root, dim, dvi.i[0] as i16, fvar)? {
        let mut sa = SiftPbLeafArgs::default();
        sa.u[0] = 4; // clause_selectivity(root, cl, fact->relid, JOIN_INNER, NULL)
        sa.p[0] = root;
        sa.p[1] = cl;
        sa.i[0] = fri.u[1] as i64;
        pb_op(PBO_SELECTIVITY, &mut sa)?;
        return Ok((sa.d[0], keys));
    }
    let dri = super::pb_q1(PBQ_REL_INFO, dim);
    let mut keys = dri.d[1].max(1.0) * lookup_keys_guess_rs(root, fact, fvi.i[0] as i16, dim)?;
    let lim = subquery_limit(root, dim);
    if lim >= 0.0 {
        keys = keys.min(lim.max(1.0));
    }
    let sa = super::pb_op2(PBO_STATS, 3, root, fvar.cast_mut())?;
    Ok(((keys / sa.d[0].max(1.0)).min(1.0), keys))
}

fn off_key_quals(rel: *mut c_void, lead: i16) -> Result<*mut c_void, SiftError> {
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let relid = ri.u[1];
    let rli = super::pb_q1(PBQ_REL_LISTS, rel);
    let mut rest: *mut c_void = ptr::null_mut();
    for i in 0..list_len(rli.p[0]) {
        let r = list_nth(rli.p[0], i);
        let rii = super::pb_q1(PBQ_RESTRICT_INFO, r);
        let mut ex = SiftPbLeafArgs::default();
        ex.u[0] = 1; // pull_varattnos(clause, relid, &atts)
        ex.p[0] = rii.p[0];
        ex.u[1] = relid;
        pb_op(PBO_EXPR_EXTRACT, &mut ex)?;
        if lead == 0 || !bms_is_member((lead as i32) - FIRST_LOW_INVALID_HEAP_ATT, ex.p[0]) {
            rest = pg_lappend(rest, r)?;
        }
    }
    Ok(rest)
}

fn off_key_sel_rs(
    root: *mut c_void,
    rel: *mut c_void,
    lead: i16,
    cap: f64,
) -> Result<f64, SiftError> {
    let rest = off_key_quals(rel, lead)?;
    if rest.is_null() {
        return Ok(1.0f64.min(cap));
    }
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let rli = super::pb_q1(PBQ_REL_LISTS, rel);
    let baserestrict = rli.p[0];
    let statlist = rli.p[2];
    if statlist.is_null() && ri.d[0] > 0.0 && ri.d[1] > 1.0 {
        let n_all = list_len(baserestrict);
        let n_rest = list_len(rest);
        if n_rest == n_all {
            return Ok((ri.d[1] / ri.d[0]).min(cap));
        }
        if n_all - n_rest == 1 {
            let mut lead_sel = -1.0;
            for i in 0..n_all {
                let r = list_nth(baserestrict, i);
                if !list_member_ptr(rest, r) {
                    let rii = super::pb_q1(PBQ_RESTRICT_INFO, r);
                    if (rii.u[0] & 1) == 0 && rii.d[0] > 0.0 && rii.d[0] <= 1.0 {
                        lead_sel = rii.d[0];
                    }
                    break;
                }
            }
            if lead_sel > 0.0 {
                return Ok(((ri.d[1] / ri.d[0]) / lead_sel).min(1.0).min(cap));
            }
        }
    }
    let mut sa = SiftPbLeafArgs::default();
    sa.u[0] = 1;
    sa.p[0] = root;
    sa.p[1] = rest;
    sa.i[0] = ri.u[1] as i64;
    pb_op(PBO_SELECTIVITY, &mut sa)?;
    Ok(sa.d[0].min(cap))
}

pub(crate) fn off_key_prune_rs(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    cap: f64,
) -> Result<(f64, f64), SiftError> {
    let lead = lead_heap_att_rs(ix)?;
    let rest = off_key_quals(rel, lead)?;
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let mut sa = SiftPbLeafArgs::default();
    sa.u[0] = 1;
    sa.p[0] = root;
    sa.p[1] = rest;
    sa.i[0] = ri.u[1] as i64;
    pb_op(PBO_SELECTIVITY, &mut sa)?;
    let sel = sa.d[0].min(cap);
    let prune = index_prune_rs(root, rel, ix, rest)?.min(cap);
    Ok((prune, sel))
}

pub(crate) fn stat_int_span_rs(
    root: *mut c_void,
    v: *const c_void,
    require_unique: bool,
) -> Result<Option<(i64, i64, f64, bool)>, SiftError> {
    let mut sa = SiftPbLeafArgs::default();
    sa.u[0] = 4; // stat_int_span over MCV + HISTOGRAM
    sa.p[0] = root;
    sa.p[1] = v.cast_mut();
    sa.u[1] = u64::from(require_unique);
    pb_op(PBO_STATS, &mut sa)?;
    if sa.u[0] != 0 {
        Ok(Some((sa.i[0], sa.i[1], sa.d[0], sa.u[1] != 0)))
    } else {
        Ok(None)
    }
}

pub(crate) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match op {
        PB_CALL_GROUP_SPILL_COST => {
            a.d[0] = group_spill_cost_rs(a.p[0], a.d[0], a.d[1], a.p[1].cast())?;
            Ok(())
        }
        PB_CALL_LOOKUP_KEYS_GUESS => {
            a.d[0] = lookup_keys_guess_rs(a.p[0], a.p[1], a.i[0] as i16, a.p[2])?;
            Ok(())
        }
        PB_CALL_LOOKUPS_GUESS => {
            a.d[0] = lookups_guess_rs(
                a.p[0],
                a.p[1],
                a.p[2].cast(),
                a.p[3].cast(),
                a.i[0] as usize,
                a.d[0],
            )?;
            Ok(())
        }
        PB_CALL_CTE_ROOT => {
            a.p[0] = cte_root_rs(a.p[0], a.p[1]);
            Ok(())
        }
        PB_CALL_BASE_LEAD_ATT => {
            a.i[0] = if a.u[1] != 0 {
                let mut ca = SiftPbLeafArgs::default();
                ca.u[0] = 42; // sift_agg_table_lead(relid)
                ca.u[1] = a.u[0];
                pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
                ca.i[0]
            } else {
                lead_heap_att_rs(a.p[0])? as i64
            };
            Ok(())
        }
        PB_CALL_JOIN_KEY_SHARE => {
            let (sh, keys) =
                join_key_share_rs(a.p[0], a.p[1], a.i[0] as i16, a.p[2], a.p[3], a.p[4])?;
            a.d[0] = sh;
            if !a.p[5].is_null() {
                // SAFETY: caller provides writable `double *keys`.
                unsafe { *a.p[5].cast::<f64>() = keys };
            }
            Ok(())
        }
        PB_CALL_OFF_KEY_SEL => {
            a.d[0] = off_key_sel_rs(a.p[0], a.p[1], a.i[0] as i16, a.d[0])?;
            Ok(())
        }
        PB_CALL_STAT_INT_SPAN => {
            let res = stat_int_span_rs(a.p[0], a.p[1], a.u[0] != 0)?;
            let mut sa = SiftPbLeafArgs::default();
            // Even when lo > hi, write ndv_out / isdefault_out / lo_out / hi_out
            if let Some((lo, hi, ndv, isdef)) = res {
                a.u[0] = 1;
                a.i[0] = lo;
                a.i[1] = hi;
                a.d[0] = ndv;
                a.u[1] = u64::from(isdef);
            } else {
                // Retrieve ndv/isdefault even on empty span
                sa.u[0] = 3;
                sa.p[0] = a.p[0];
                sa.p[1] = a.p[1];
                pb_op(PBO_STATS, &mut sa)?;
                a.u[0] = 0;
                a.i[0] = i64::MAX;
                a.i[1] = i64::MIN;
                a.d[0] = sa.d[0];
                a.u[1] = sa.u[0];
            }
            Ok(())
        }
        PB_CALL_CARD_LEAF => {
            a.i[0] = card_leaf_rs(a.p[0], a.i[0] as i32)? as i64;
            Ok(())
        }
        PB_CALL_CARD_GROUP_EST => {
            a.d[0] = card_group_estimate_rs(a.p[0], a.p[1], a.p[2], a.p[3], a.d[0])?;
            Ok(())
        }
        _ => dispatch_scan(op, a),
    }
}
