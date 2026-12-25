//! Replaces `src/host_pg/plan_bridge_cost.c` (sections 1-4):
//! hash-group spill cost, preagg answered share, lookup-key guesses,
//! key-share & stat-span helpers, and cardinality group estimates.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};

use crate::flip6_planner::cost_ffi::{sift_rs_f6_lookup_keys_guess, sift_rs_f6_lookups_guess};
use sift_cost::card_stats::{card_ndv, card_ndv_multi};
use sift_cost::group_spill_cost_exact;
use sift_host::SiftError;
use sift_plan_ir::PgCostParams;

use crate::agg_plan_ffi::cost::SiftCardStatsView;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;

use super::card::{const_array_len_rs, strip_relabel};
use super::card_groups::card_groups_rs;
use super::core_bridge::snapshot_cost_params;
use super::cost_scan::{dispatch_scan, key_pg_ndv_rs};
use super::price::{index_prune_rs, lead_heap_att_rs};
use super::{
    PB_CALL_BASE_LEAD_ATT, PB_CALL_CARD_GROUP_EST, PB_CALL_CARD_LEAF, PB_CALL_CTE_ROOT,
    PB_CALL_GROUP_SPILL_COST, PB_CALL_JOIN_KEY_SHARE, PB_CALL_LOOKUP_KEYS_GUESS,
    PB_CALL_LOOKUPS_GUESS, PB_CALL_OFF_KEY_SEL, PB_CALL_STAT_INT_SPAN, PBO_BMS, PBO_CAT_OID,
    PBO_EXPR_BUILD, PBO_EXPR_EXTRACT, PBO_PRED, PBO_SELECTIVITY, PBO_SIFT_PLAN_CALL, PBO_STATS,
    PBQ_CONST_INFO, PBQ_INDEX_INFO, PBQ_MISC_NODE_INFO, PBQ_OP_FUNC_INFO, PBQ_PLANNER_INFO,
    PBQ_PLANNER_REL, PBQ_PLANNER_RT, PBQ_QUERY_INFO, PBQ_QUERY_LISTS, PBQ_REL_INFO, PBQ_REL_LISTS,
    PBQ_RESTRICT_INFO, PBQ_RTE_INFO, PBQ_SPEC_INFO, PBQ_TLE_INFO, PBQ_VAR_INFO, SiftPbLeafArgs,
    TAG_CONST, TAG_FUNCEXPR, TAG_OPEXPR, TAG_RELABEL, TAG_SAOP, TAG_VAR, bms_is_member,
    bms_next_member, list_len, list_member_ptr, list_nth, list_nth_int, node_tag, pb_op, pb_q,
    pg_cat_oid, pg_copy_object, pg_expr_mut, pg_lappend, pg_list_free, pg_list_make1, pg_pred,
};

const F_EQSEL: u64 = 101;
const RELOPT_BASEREL: u64 = 0;
const RELOPT_JOINREL: u64 = 1;
const RELOPT_OTHER_MEMBER_REL: u64 = 2;
const RTE_RELATION: u64 = 0;
const RTE_SUBQUERY: u64 = 1;
const RTE_FUNCTION: u64 = 3;
const RTE_VALUES: u64 = 5;
const RTE_CTE: u64 = 6;
const LIMIT_OPTION_COUNT: u64 = 0;
const STATS_EXT_NDISTINCT: u64 = b'd' as u64;
const FIRST_LOW_INVALID_HEAP_ATT: i32 = -7;
const SIFT_CSTAT_HAS_NDV: u16 = 1 << 1;

pub(crate) fn card_leaf_value_rs(typid: u32, raw_i64: i64) -> Option<i64> {
    match typid {
        INT2OID | INT4OID | DATEOID | INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => Some(raw_i64),
        _ => None,
    }
}

pub(crate) fn card_leaf_rs(ix: *const c_void, col: i32) -> Result<i32, SiftError> {
    let ii = super::pb_q1(PBQ_INDEX_INFO, ix.cast_mut());
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 36; // SIFT_INVARIANT(col < ncolumns) + sift_agg_rel_card_leaf(ix->indexoid, col)
    ca.u[1] = ii.u[0];
    ca.i[0] = col as i64;
    ca.i[1] = ii.i[0];
    pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
    Ok(ca.i[0] as i32)
}

pub(crate) fn card_ndistinct_stats_rs(rel: *const c_void) -> bool {
    let rli = super::pb_q1(PBQ_REL_LISTS, rel.cast_mut());
    let statlist = rli.p[2];
    for i in 0..list_len(statlist) {
        let mut mi = SiftPbLeafArgs::default();
        mi.p[0] = list_nth(statlist, i);
        mi.u[0] = 13; // StatisticExtInfo.kind
        if pb_q(PBQ_MISC_NODE_INFO, &mut mi) == STATS_EXT_NDISTINCT {
            return true;
        }
    }
    false
}

pub(crate) fn card_mixed_groups_rs(
    root: *mut c_void,
    group_exprs: *const c_void,
    d: &mut [f64],
    rows: f64,
) -> Result<f64, SiftError> {
    for (i, slot) in d.iter_mut().enumerate() {
        if *slot < 0.0 {
            let one = pg_list_make1(list_nth(group_exprs, i as i32))?;
            let mut eg = SiftPbLeafArgs::default();
            eg.u[0] = 5;
            eg.p[0] = root;
            eg.p[1] = one;
            eg.d[0] = rows;
            let res = pb_op(PBO_SELECTIVITY, &mut eg);
            let _ = pg_list_free(one);
            res?;
            *slot = eg.d[0];
        }
    }
    let mut eg = SiftPbLeafArgs::default();
    eg.u[0] = 5;
    eg.p[0] = root;
    eg.p[1] = group_exprs.cast_mut();
    eg.d[0] = rows;
    pb_op(PBO_SELECTIVITY, &mut eg)?;
    Ok(card_ndv_multi(d, rows, 0.0).min(eg.d[0]))
}

pub(crate) fn card_group_estimate_rs(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    group_exprs: *mut c_void,
    rows: f64,
) -> Result<f64, SiftError> {
    let view: *const SiftCardStatsView = if ix.is_null() {
        ptr::null()
    } else {
        let ii = super::pb_q1(PBQ_INDEX_INFO, ix.cast_mut());
        if (ii.u[3] & 1) != 0 {
            ptr::null()
        } else {
            let mut va = SiftPbLeafArgs::default();
            va.u[0] = 34; // sift_agg_rel_card_view(ix->indexoid, false)
            va.u[1] = ii.u[0];
            va.u[2] = 0;
            pb_op(PBO_SIFT_PLAN_CALL, &mut va)?;
            va.p[0].cast()
        }
    };
    let groups = card_groups_rs(root, rel, ix, view, group_exprs, rows.max(1.0))?;
    if groups >= 1.0 {
        return Ok(groups);
    }
    let mut eg = SiftPbLeafArgs::default();
    eg.u[0] = 5;
    eg.p[0] = root;
    eg.p[1] = group_exprs;
    eg.d[0] = rows;
    pb_op(PBO_SELECTIVITY, &mut eg)?;
    Ok(eg.d[0])
}

// ============================================================================
// 1. Hash-Group Spill Cost
// ============================================================================

pub(crate) fn group_spill_cost_rs(
    spec: *const c_void,
    groups: f64,
    rows: f64,
    need_bytes_out: *mut f64,
) -> Result<f64, SiftError> {
    let p = PgCostParams::from(snapshot_cost_params());
    let sp = super::pb_op1(PBO_SIFT_PLAN_CALL, 37, spec.cast_mut())?;
    let nkeys = sp.i[0] as i32;
    let naggs = sp.i[1] as i32;
    let slot64_bytes = sp.u[0] as usize;
    let acc_bytes = sp.u[1] as usize;
    let relid = sp.u[2] as u32;
    let is_table = (sp.u[3] & 1) != 0;
    let budget = sp.d[0];

    let mut eff = groups;
    if nkeys > 1 && relid != 0 {
        let mut va = SiftPbLeafArgs::default();
        va.u[0] = 34;
        va.u[1] = relid as u64;
        va.u[2] = u64::from(is_table);
        pb_op(PBO_SIFT_PLAN_CALL, &mut va)?;
        let view = va.p[0].cast::<SiftCardStatsView>();
        let total = if let Some(sv) = unsafe { view.as_ref() } {
            (sv.total_live_rows as f64).max(1.0)
        } else {
            rows.max(1.0)
        };
        let mut ndvs = Vec::with_capacity(nkeys as usize);
        let mut all_ok = true;
        let sp_ref = unsafe { &*spec.cast::<CSiftAggSpec>() };
        for i in 0..nkeys {
            let k = unsafe { *sp_ref.key.add(i as usize) };
            if k.src != 0 || k.derive != 0 || (k.attno <= 0 && k.jleaf <= 0) {
                all_ok = false;
                break;
            }
            let is_col = k.attno > 0;
            let attno = k.attno as i32;
            let jleaf = k.jleaf as i32;
            let leaf = if view.is_null() {
                -1
            } else if jleaf > 0 {
                jleaf - 1
            } else if is_col {
                if is_table {
                    attno - 1
                } else {
                    let mut cl = SiftPbLeafArgs::default();
                    cl.u[0] = 39; // sift_agg_rel_card_leaf(relid, attno - 1)
                    cl.u[1] = relid as u64;
                    cl.i[0] = (attno - 1) as i64;
                    pb_op(PBO_SIFT_PLAN_CALL, &mut cl)?;
                    cl.i[0] as i32
                }
            } else {
                -1
            };
            let mut ndv = 0.0;
            if leaf >= 0
                && let Some(sv) = unsafe { view.as_ref() }
                && (leaf as u32) < sv.ncols
                && !sv.cols.is_null()
            {
                // SAFETY: `leaf < sv.ncols`.
                let cs = unsafe { &*sv.cols.add(leaf as usize) };
                if (cs.flags & SIFT_CSTAT_HAS_NDV) != 0 && cs.ndv_est > 0.0 {
                    ndv = card_ndv(cs.ndv_est, total, rows.max(1.0));
                }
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
    if !need_bytes_out.is_null() {
        // SAFETY: caller provides writable `need_bytes_out`.
        unsafe { *need_bytes_out = need };
    }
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
        let vi = super::pb_q1(PBQ_VAR_INFO, node);
        if vi.u[0] as u32 == relid && vi.u[2] == 0 {
            let b = super::pb_op1(PBO_EXPR_BUILD, 3, node)?;
            return Ok(b.p[0]);
        }
    }
    if tag == super::TAG_PARAM {
        let b = super::pb_op1(PBO_EXPR_BUILD, 4, node)?;
        return Ok(b.p[0]);
    }
    pg_expr_mut(node, &mut |child| probe_qual_mut(child, relid))
}

pub(crate) fn preagg_answered_rs(
    root: *mut c_void,
    rel: *const c_void,
    ix: *const c_void,
    spec: *const c_void,
) -> Result<f64, SiftError> {
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 40; // check preagg answered eligibility
    ca.p[0] = root;
    ca.p[1] = rel.cast_mut();
    ca.p[2] = ix.cast_mut();
    ca.p[3] = spec.cast_mut();
    pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
    if ca.u[0] == 0 {
        return Ok(0.0);
    }
    let ri = super::pb_q1(PBQ_REL_INFO, rel.cast_mut());
    let relid = ri.u[1] as u32;
    let rli = super::pb_q1(PBQ_REL_LISTS, rel.cast_mut());
    let mut quals: *mut c_void = ptr::null_mut();
    for i in 0..list_len(rli.p[0]) {
        let rii = super::pb_q1(PBQ_RESTRICT_INFO, list_nth(rli.p[0], i));
        quals = pg_lappend(quals, probe_qual_mut(rii.p[0], relid)?)?;
    }
    let ans = super::pb_op3(
        PBO_SIFT_PLAN_CALL,
        41,
        ix.cast_mut(),
        spec.cast_mut(),
        quals,
    )?;
    Ok(ans.d[0])
}

// ============================================================================
// 3. Lookup Key-Count Guesses & CTE Root
// ============================================================================

pub(crate) fn cte_root_rs(root: *mut c_void, rte: *mut c_void) -> *mut c_void {
    let rti = super::pb_q1(PBQ_RTE_INFO, rte);
    let levelsup = rti.u[4];
    let ctename_p = rti.p[5].cast::<c_char>();
    let mut owner = root;
    for _ in 0..levelsup {
        if owner.is_null() {
            return ptr::null_mut();
        }
        let pi = super::pb_q1(PBQ_PLANNER_INFO, owner);
        owner = pi.p[6];
    }
    if owner.is_null() || ctename_p.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `ctename_p` is NUL-terminated.
    let target = unsafe { CStr::from_ptr(ctename_p) }.to_bytes();
    let pi = super::pb_q1(PBQ_PLANNER_INFO, owner);
    let ql = super::pb_q1(PBQ_QUERY_LISTS, pi.p[0]);
    let ctes = ql.p[5];
    for ndx in 0..list_len(ctes) {
        let cte = list_nth(ctes, ndx);
        let ci = super::pb_q_sub(PBQ_MISC_NODE_INFO, cte, 14);
        let nm = ci.p[0].cast::<c_char>();
        if !nm.is_null() && unsafe { CStr::from_ptr(nm) }.to_bytes() == target {
            if ci.u[0] != 0 {
                return ptr::null_mut();
            }
            let mut sr = SiftPbLeafArgs::default();
            sr.p[0] = root;
            sr.p[1] = owner;
            sr.i[0] = ndx as i64;
            sr.u[0] = 15; // resolve cte_plan_ids[ndx] -> root->glob->subroots[id - 1]
            pb_q(PBQ_MISC_NODE_INFO, &mut sr);
            return sr.p[0];
        }
    }
    ptr::null_mut()
}

fn filter_counted(root: *mut c_void, ri: *const c_void) -> Result<bool, SiftError> {
    let rii = super::pb_q1(PBQ_RESTRICT_INFO, ri.cast_mut());
    let cl = rii.p[0];
    let tag = node_tag(cl);
    if tag != TAG_OPEXPR && tag != TAG_SAOP {
        return Ok(true);
    }
    let oi = super::pb_q1(PBQ_OP_FUNC_INFO, cl);
    let args = oi.p[0];
    if list_len(args) != 2 {
        return Ok(true);
    }
    let sa = super::pb_op2(PBO_STATS, 1, root, args)?;
    if sa.u[0] == 0 {
        return Ok(pg_pred(1, list_nth(args, 0), ptr::null(), 0)?
            && pg_pred(1, list_nth(args, 1), ptr::null(), 0)?);
    }
    Ok(sa.u[1] != 0)
}

fn lookup_counted(root: *mut c_void, lookup: *const c_void) -> Result<bool, SiftError> {
    let ri = super::pb_q1(PBQ_REL_INFO, lookup.cast_mut());
    if ri.u[0] == RELOPT_JOINREL {
        let mut all = true;
        let mut r = -1;
        loop {
            r = bms_next_member(ri.p[0], r);
            if r < 0 {
                break;
            }
            let pr = super::pb_q_i0(PBQ_PLANNER_REL, root, r as i64);
            if !pr.p[0].is_null() {
                all &= lookup_counted(root, pr.p[0])?;
            }
        }
        return Ok(all);
    }
    let rta = super::pb_q_sub(PBQ_PLANNER_RT, root, ri.u[1]);
    let rti = super::pb_q1(PBQ_RTE_INFO, rta.p[0]);
    if rti.u[0] == RTE_VALUES {
        return Ok(true);
    }
    if rti.u[0] == RTE_FUNCTION && list_len(rti.p[3]) == 1 {
        let mi = super::pb_q_sub(PBQ_MISC_NODE_INFO, list_nth(rti.p[3], 0), 5);
        if node_tag(mi.p[0]) == TAG_FUNCEXPR {
            let fi = super::pb_q1(PBQ_OP_FUNC_INFO, mi.p[0]);
            for i in 0..list_len(fi.p[0]) {
                if node_tag(list_nth(fi.p[0], i)) != TAG_CONST {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
    }
    if rti.u[0] != RTE_RELATION {
        return Ok(false);
    }
    let rli = super::pb_q1(PBQ_REL_LISTS, lookup.cast_mut());
    for i in 0..list_len(rli.p[0]) {
        if !filter_counted(root, list_nth(rli.p[0], i))? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn scan_filtered_bases(p: *const c_void, relids: *const c_void) -> (bool, f64) {
    let pi = super::pb_q1(PBQ_PLANNER_INFO, p.cast_mut());
    let size = pi.i[0] as i32;
    let (mut nrel, mut nfilt) = (0, 0);
    let mut min_rows = 0.0f64;
    for r in 1..size {
        if !relids.is_null() && !bms_is_member(r, relids) {
            continue;
        }
        let pr = super::pb_q_i0(PBQ_PLANNER_REL, p.cast_mut(), r as i64);
        if pr.p[0].is_null() {
            continue;
        }
        let ri = super::pb_q1(PBQ_REL_INFO, pr.p[0]);
        if ri.u[0] != RELOPT_BASEREL {
            continue;
        }
        let rli = super::pb_q1(PBQ_REL_LISTS, pr.p[0]);
        nrel += 1;
        if !rli.p[0].is_null() {
            nfilt += 1;
        }
        let rmax = ri.d[1].max(1.0);
        min_rows = if nrel == 1 { rmax } else { min_rows.min(rmax) };
    }
    let is_corr = nrel >= 2 && nfilt >= 2;
    (is_corr, if is_corr { min_rows } else { 0.0 })
}

fn correlated_join_cap(root: *mut c_void, lookup: *const c_void) -> (bool, f64) {
    let ri = super::pb_q1(PBQ_REL_INFO, lookup.cast_mut());
    if ri.u[0] == RELOPT_JOINREL {
        return scan_filtered_bases(root, ri.p[0]);
    }
    if ri.u[0] == RELOPT_BASEREL {
        let rta = super::pb_q_sub(PBQ_PLANNER_RT, root, ri.u[1]);
        let rti = super::pb_q1(PBQ_RTE_INFO, rta.p[0]);
        let rli = super::pb_q1(PBQ_REL_LISTS, lookup.cast_mut());
        let sub = if rti.u[0] == RTE_SUBQUERY {
            rli.p[3]
        } else if rti.u[0] == RTE_CTE {
            cte_root_rs(root, rta.p[0])
        } else {
            ptr::null_mut()
        };
        if !sub.is_null() {
            let spi = super::pb_q1(PBQ_PLANNER_INFO, sub);
            let ql = super::pb_q1(PBQ_QUERY_LISTS, spi.p[0]);
            if ql.p[7].is_null() {
                return scan_filtered_bases(sub, ptr::null());
            }
        }
    }
    (false, 0.0)
}

pub(crate) fn lookup_keys_guess_rs(
    root: *mut c_void,
    rel: *mut c_void,
    att: i16,
    lookup: *const c_void,
) -> Result<f64, SiftError> {
    let (is_corr, corr_cap) = correlated_join_cap(root, lookup);
    let counted = lookup_counted(root, lookup)?;
    let lri = super::pb_q1(PBQ_REL_INFO, lookup.cast_mut());
    let lrows = lri.d[1];
    let rows = lrows.max(1.0);
    let (mut has_stat, mut isdefault, mut nd) = (false, true, 0.0);
    if (is_corr && corr_cap > rows) || !counted {
        let ri = super::pb_q1(PBQ_REL_INFO, rel);
        let mut sa = SiftPbLeafArgs::default();
        sa.u[0] = 2; // examine var(rel->relid, att) -> (nd, isdefault)
        sa.p[0] = root;
        sa.u[1] = ri.u[1];
        sa.i[0] = att as i64;
        pb_op(PBO_STATS, &mut sa)?;
        nd = sa.d[0];
        isdefault = sa.u[0] != 0;
        has_stat = true;
    }
    Ok(sift_rs_f6_lookup_keys_guess(
        has_stat, isdefault, nd, lrows, counted, is_corr, corr_cap,
    ))
}

pub(crate) fn lookups_guess_rs(
    root: *mut c_void,
    rel: *mut c_void,
    atts: *const i16,
    lookups: *const *mut c_void,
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
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    Ok(unsafe {
        sift_rs_f6_lookups_guess(att_s.as_ptr(), g.as_ptr(), n as u32, ri.d[1], input_rows)
    })
}
