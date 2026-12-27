//! Replaces `src/host_pg/plan_bridge_cost.c` (sections 1-4):
//! hash-group spill cost, preagg answered share, lookup-key guesses,
//! key-share & stat-span helpers, and cardinality group estimates.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;
use crate::plan::pb::leaf_helpers::{pb_op1, pb_op2, pb_op3};
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use core::slice;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};

use crate::plan::cost::pricing::{sift_rs_f6_lookup_keys_guess, sift_rs_f6_lookups_guess};
use sift_cost::card_stats::{card_ndv, card_ndv_multi};
use sift_cost::group_spill_cost_exact;
use sift_host::SiftError;
use sift_plan_ir::PgCostParams;

use crate::plan::cost::model::SiftCardStatsView;
use sift_pg_agg_abi::agg::CSiftAggSpec;

use super::card_groups::card_groups_rs;
use super::core_bridge::snapshot_cost_params;
use super::cost_scan::key_pg_ndv_rs;
use super::{
    PB_TAG_SAOP as TAG_SAOP, SiftPbLeafArgs, bms_is_member, bms_next_member, list_len, list_nth,
    node_tag, pg_expr_mut, pg_lappend, pg_list_free, pg_list_make1,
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

pub fn card_leaf_rs(ix: *const c_void, col: i32) -> Result<i32, SiftError> {
    let ii = query::index_info(ix.cast_mut());
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 36; // SIFT_INVARIANT(col < ncolumns) + sift_agg_rel_card_leaf(ix->indexoid, col)
    ca.u[1] = ii.oid;
    ca.i[0] = col as i64;
    ca.i[1] = ii.columns;
    backend::sift_range::op_sift_call(&mut ca)?;
    Ok(ca.i[0] as i32)
}

pub fn card_ndistinct_stats_rs(rel: *const c_void) -> bool {
    let rli = query::rel_lists(rel.cast_mut());
    let statlist = rli.stats;
    for i in 0..list_len(statlist) {
        if query::node_fields::stats_kind(list_nth(statlist, i)) == STATS_EXT_NDISTINCT {
            return true;
        }
    }
    false
}

pub fn card_mixed_groups_rs(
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
            let res = backend::core_ops::tail::selectivity(&mut eg);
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
    backend::core_ops::tail::selectivity(&mut eg)?;
    Ok(card_ndv_multi(d, rows, 0.0).min(eg.d[0]))
}

pub fn card_group_estimate_rs(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    group_exprs: *mut c_void,
    rows: f64,
) -> Result<f64, SiftError> {
    let view: *const SiftCardStatsView = if ix.is_null() {
        ptr::null()
    } else {
        let ii = query::index_info(ix.cast_mut());
        if (ii.flags & 1) != 0 {
            ptr::null()
        } else {
            let mut va = SiftPbLeafArgs::default();
            va.u[0] = 34; // sift_agg_rel_card_view(ix->indexoid, false)
            va.u[1] = ii.oid;
            va.u[2] = 0;
            backend::sift_range::op_sift_call(&mut va)?;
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
    backend::core_ops::tail::selectivity(&mut eg)?;
    Ok(eg.d[0])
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
    let sp = pb_op1(backend::sift_range::op_sift_call, 37, spec.cast_mut())?;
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
        backend::sift_range::op_sift_call(&mut va)?;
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
                    let mut cl = SiftPbLeafArgs::default();
                    cl.u[0] = 39; // sift_agg_rel_card_leaf(relid, attno - 1)
                    cl.u[1] = relid as u64;
                    cl.i[0] = (attno - 1) as i64;
                    backend::sift_range::op_sift_call(&mut cl)?;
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
        let vi = query::var_info(node);
        if vi.varno as u32 == relid && vi.levelsup == 0 {
            let b = pb_op1(backend::core_ops::expr_build, 3, node)?;
            return Ok(b.p[0]);
        }
    }
    if tag == crate::plan::consts::TAG_PARAM {
        let b = pb_op1(backend::core_ops::expr_build, 4, node)?;
        return Ok(b.p[0]);
    }
    pg_expr_mut(node, &mut |child| probe_qual_mut(child, relid))
}

pub fn preagg_answered_rs(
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
    backend::sift_range::op_sift_call(&mut ca)?;
    if ca.u[0] == 0 {
        return Ok(0.0);
    }
    let ri = query::rel_info(rel.cast_mut());
    let relid = ri.relid as u32;
    let rli = query::rel_lists(rel.cast_mut());
    let mut quals: *mut c_void = ptr::null_mut();
    for i in 0..list_len(rli.restrictions) {
        let rii = query::restrict_info(list_nth(rli.restrictions, i));
        quals = pg_lappend(quals, probe_qual_mut(rii.clause, relid)?)?;
    }
    let ans = pb_op3(
        backend::sift_range::op_sift_call,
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

pub fn cte_root_rs(root: *mut c_void, rte: *mut c_void) -> *mut c_void {
    let rti = query::rte_info(rte);
    let levelsup = rti.levelsup;
    let ctename_p = rti.cte_name.cast::<c_char>();
    let mut owner = root;
    for _ in 0..levelsup {
        if owner.is_null() {
            return ptr::null_mut();
        }
        let pi = query::planner_info(owner);
        owner = pi.parent_root;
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
            let sr = query::node_fields::subroot(root, owner, ndx as i64);
            return sr;
        }
    }
    ptr::null_mut()
}

fn filter_counted(root: *mut c_void, ri: *const c_void) -> Result<bool, SiftError> {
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
    let sa = pb_op2(backend::core_ops::tail::stats, 1, root, args)?;
    if sa.u[0] == 0 {
        return Ok((pg_leaf::ast_has_vars(list_nth(args, 0))? != 0)
            && (pg_leaf::ast_has_vars(list_nth(args, 1))? != 0));
    }
    Ok(sa.u[1] != 0)
}

fn lookup_counted(root: *mut c_void, lookup: *const c_void) -> Result<bool, SiftError> {
    let ri = query::rel_info(lookup.cast_mut());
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
    let rli = query::rel_lists(lookup.cast_mut());
    for i in 0..list_len(rli.restrictions) {
        if !filter_counted(root, list_nth(rli.restrictions, i))? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn scan_filtered_bases(p: *const c_void, relids: *const c_void) -> (bool, f64) {
    let pi = query::planner_info(p.cast_mut());
    let size = pi.array_size as i32;
    let (mut nrel, mut nfilt) = (0, 0);
    let mut min_rows = 0.0f64;
    for r in 1..size {
        if !relids.is_null() && !bms_is_member(r, relids) {
            continue;
        }
        let pr = query::planner_rel(p.cast_mut(), r as i64);
        if pr.is_null() {
            continue;
        }
        let ri = query::rel_info(pr);
        if ri.kind != RELOPT_BASEREL {
            continue;
        }
        let rli = query::rel_lists(pr);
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

fn correlated_join_cap(root: *mut c_void, lookup: *const c_void) -> (bool, f64) {
    let ri = query::rel_info(lookup.cast_mut());
    if ri.kind == RELOPT_JOINREL {
        return scan_filtered_bases(root, ri.relids);
    }
    if ri.kind == RELOPT_BASEREL {
        let rta = query::planner_rt(root, ri.relid);
        let rti = query::rte_info(rta);
        let rli = query::rel_lists(lookup.cast_mut());
        let sub = if rti.kind == RTE_SUBQUERY {
            rli.subroot
        } else if rti.kind == RTE_CTE {
            cte_root_rs(root, rta)
        } else {
            ptr::null_mut()
        };
        if !sub.is_null() {
            let spi = query::planner_info(sub);
            let ql = query::query_lists(spi.parse);
            if ql.set_operations.is_null() {
                return scan_filtered_bases(sub, ptr::null());
            }
        }
    }
    (false, 0.0)
}

pub fn lookup_keys_guess_rs(
    root: *mut c_void,
    rel: *mut c_void,
    att: i16,
    lookup: *const c_void,
) -> Result<f64, SiftError> {
    let (is_corr, corr_cap) = correlated_join_cap(root, lookup);
    let counted = lookup_counted(root, lookup)?;
    let lri = query::rel_info(lookup.cast_mut());
    let lrows = lri.rows;
    let rows = lrows.max(1.0);
    let (mut has_stat, mut isdefault, mut nd) = (false, true, 0.0);
    if (is_corr && corr_cap > rows) || !counted {
        let ri = query::rel_info(rel);
        let mut sa = SiftPbLeafArgs::default();
        sa.u[0] = 2; // examine var(rel->relid, att) -> (nd, isdefault)
        sa.p[0] = root;
        sa.u[1] = ri.relid;
        sa.i[0] = att as i64;
        backend::core_ops::tail::stats(&mut sa)?;
        nd = sa.d[0];
        isdefault = sa.u[0] != 0;
        has_stat = true;
    }
    Ok(sift_rs_f6_lookup_keys_guess(
        has_stat, isdefault, nd, lrows, counted, is_corr, corr_cap,
    ))
}

pub fn lookups_guess_rs(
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
    let ri = query::rel_info(rel);
    Ok(unsafe {
        sift_rs_f6_lookups_guess(att_s.as_ptr(), g.as_ptr(), n as u32, ri.rows, input_rows)
    })
}
