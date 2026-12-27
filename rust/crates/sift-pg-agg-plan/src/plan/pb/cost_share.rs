//! Split from `pb/cost.rs`: key-share, off-key selectivity/pruning,
//! integer stat spans, and cost call dispatcher.

use super::backend;
use super::backend::query;
use crate::plan::pb::leaf_helpers::pb_op2;
use crate::plan::pb::range::range_join_strip_var;
use core::ffi::c_int;
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::{INT4OID, INT8OID};

use sift_host::SiftError;

use super::card::const_array_len_rs;
use super::cost::{
    card_group_estimate_rs, card_leaf_rs, cte_root_rs, group_spill_cost_rs, lookup_keys_guess_rs,
    lookups_guess_rs,
};

use super::price::{index_prune_rs, lead_heap_att_rs};
use super::{
    PB_TAG_SAOP as TAG_SAOP, SiftPbLeafArgs, bms_is_member, bms_next_member, list_len,
    list_member_ptr, list_nth, node_tag, pg_cat_oid, pg_copy_object, pg_lappend,
};
use crate::plan::consts::{TAG_CONST, TAG_OPEXPR};

use crate::plan::consts::FIRST_LOW_INVALID_HEAP_ATT;
use crate::plan::consts::{
    F_EQSEL, LIMIT_OPTION_COUNT, RELOPT_BASEREL, RELOPT_JOINREL, RTE_CTE,
    RTE_SUBQUERY_WORD as RTE_SUBQUERY,
};

// ============================================================================
// 4. Key-Share & Stat Span Helpers
// ============================================================================

fn same_var(n: *const c_void, vno: u32, vatt: i16) -> bool {
    let a = range_join_strip_var(n);
    if a.is_null() {
        return false;
    }
    let vi = query::var_info(a.cast_mut());
    vi.varno as u32 == vno && vi.attno as i16 == vatt
}

fn const_keys_clause(
    ri: *const c_void,
    vno: u32,
    vatt: i16,
) -> Result<Option<(*mut c_void, f64)>, SiftError> {
    let rii = query::restrict_info(ri.cast_mut());
    let c = rii.clause;
    let tag = node_tag(c);
    let mut keys = 0.0;
    if tag == TAG_OPEXPR {
        let oi = query::tail::op_func_info(c);
        if list_len(oi.args) == 2
            && pg_cat_oid(1, oi.op_or_result_type, 0, 0, 0)? == F_EQSEL
            && same_var(list_nth(oi.args, 0), vno, vatt)
            && node_tag(list_nth(oi.args, 1)) == TAG_CONST
        {
            let ci = query::const_info(list_nth(oi.args, 1));
            if ci.is_null == 0 {
                keys = 1.0;
            }
        }
    } else if tag == TAG_SAOP {
        let oi = query::tail::op_func_info(c);
        if oi.use_or != 0
            && pg_cat_oid(1, oi.op_or_result_type, 0, 0, 0)? == F_EQSEL
            && same_var(list_nth(oi.args, 0), vno, vatt)
        {
            keys = const_array_len_rs(list_nth(oi.args, 1))? as f64;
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
    let dri = query::rel_info(dim);
    if dri.kind != RELOPT_BASEREL {
        return Ok(None);
    }
    let rta = query::planner_rt(root, dri.relid);
    let rti = query::rte_info(rta);
    if rti.kind != RTE_CTE {
        return Ok(None);
    }
    let body = cte_root_rs(root, rta);
    if body.is_null() {
        return Ok(None);
    }
    let bpi = query::planner_info(body);
    let ql = query::query_lists(bpi.parse);
    if !ql.set_operations.is_null() {
        return Ok(None);
    }
    let mut ex = SiftPbLeafArgs::default();
    ex.u[0] = 16; // get_tle_by_resno
    ex.p[0] = ql.targets;
    ex.i[0] = resno as i64;
    backend::core_ops::expr_extract(&mut ex)?;
    if ex.p[0].is_null() {
        return Ok(None);
    }
    let ti = query::tail::tle_info(ex.p[0]);
    let v = range_join_strip_var(ti.expr);
    if v.is_null() {
        return Ok(None);
    }
    let vi = query::var_info(v.cast_mut());
    let fvi = query::var_info(fvar.cast_mut());
    if vi.varno as i64 >= bpi.array_size || vi.typid != fvi.typid {
        return Ok(None);
    }
    let pr = query::planner_rel(body, vi.varno as i64);
    if pr.is_null() {
        return Ok(None);
    }
    let brli = query::rel_lists(pr);
    for i in 0..list_len(brli.restrictions) {
        if let Some((cl, keys)) = const_keys_clause(
            list_nth(brli.restrictions, i),
            vi.varno as u32,
            vi.attno as i16,
        )? {
            let copy = pg_copy_object(cl)?;
            let oi = query::tail::op_func_info(copy);
            let fcopy = pg_copy_object(fvar)?;
            crate::plan::host::client::list_replace(oi.args, 0, fcopy);
            return Ok(Some((copy, keys)));
        }
    }
    Ok(None)
}

fn subquery_limit(root: *mut c_void, rel: *const c_void) -> f64 {
    if rel.is_null() {
        return -1.0;
    }
    let ri = query::rel_info(rel.cast_mut());
    if ri.kind == RELOPT_JOINREL {
        let mut best = -1.0f64;
        let mut r = -1;
        loop {
            r = bms_next_member(ri.relids, r);
            if r < 0 {
                break;
            }
            let pr = query::planner_rel(root, r as i64);
            let sub_lim = subquery_limit(root, pr);
            if sub_lim >= 0.0 && (best < 0.0 || sub_lim < best) {
                best = sub_lim;
            }
        }
        return best;
    }
    if ri.kind != RELOPT_BASEREL {
        return -1.0;
    }
    let rta = query::planner_rt(root, ri.relid);
    let rti = query::rte_info(rta);
    let rli = query::rel_lists(rel.cast_mut());
    let sub = if rti.kind == RTE_SUBQUERY {
        rli.subroot
    } else if rti.kind == RTE_CTE {
        cte_root_rs(root, rta)
    } else {
        ptr::null_mut()
    };
    if sub.is_null() {
        return -1.0;
    }
    let spi = query::planner_info(sub);
    let qi = query::query_info(spi.parse);
    if qi.limit_option != LIMIT_OPTION_COUNT
        || qi.limit_count.is_null()
        || node_tag(qi.limit_count) != TAG_CONST
    {
        return -1.0;
    }
    let ci = query::const_info(qi.limit_count);
    if ci.is_null != 0 || (ci.typid as u32 != INT8OID && ci.typid as u32 != INT4OID) {
        return -1.0;
    }
    if ci.integer >= 0 {
        ci.integer as f64
    } else {
        -1.0
    }
}

fn join_key_share_rs(
    root: *mut c_void,
    fact: *mut c_void,
    lead: i16,
    fvar: *const c_void,
    dim: *mut c_void,
    dvar: *const c_void,
) -> Result<(f64, f64), SiftError> {
    let fvi = query::var_info(fvar.cast_mut());
    let dvi = query::var_info(dvar.cast_mut());
    if lead == 0 || fvi.attno as i16 != lead {
        return Ok((1.0, 0.0));
    }
    let fri = query::rel_info(fact);
    if let Some((cl, keys)) = cte_keys_clause(root, dim, dvi.attno as i16, fvar)? {
        let mut sa = SiftPbLeafArgs::default();
        sa.u[0] = 4; // clause_selectivity(root, cl, fact->relid, JOIN_INNER, NULL)
        sa.p[0] = root;
        sa.p[1] = cl;
        sa.i[0] = fri.relid as i64;
        backend::core_ops::tail::selectivity(&mut sa)?;
        return Ok((sa.d[0], keys));
    }
    let dri = query::rel_info(dim);
    let mut keys = dri.rows.max(1.0) * lookup_keys_guess_rs(root, fact, fvi.attno as i16, dim)?;
    let lim = subquery_limit(root, dim);
    if lim >= 0.0 {
        keys = keys.min(lim.max(1.0));
    }
    let sa = pb_op2(backend::core_ops::tail::stats, 3, root, fvar.cast_mut())?;
    Ok(((keys / sa.d[0].max(1.0)).min(1.0), keys))
}

fn off_key_quals(rel: *mut c_void, lead: i16) -> Result<*mut c_void, SiftError> {
    let ri = query::rel_info(rel);
    let relid = ri.relid;
    let rli = query::rel_lists(rel);
    let mut rest: *mut c_void = ptr::null_mut();
    for i in 0..list_len(rli.restrictions) {
        let r = list_nth(rli.restrictions, i);
        let rii = query::restrict_info(r);
        let mut ex = SiftPbLeafArgs::default();
        ex.u[0] = 1; // pull_varattnos(clause, relid, &atts)
        ex.p[0] = rii.clause;
        ex.u[1] = relid;
        backend::core_ops::expr_extract(&mut ex)?;
        if lead == 0 || !bms_is_member((lead as i32) - FIRST_LOW_INVALID_HEAP_ATT, ex.p[0]) {
            rest = pg_lappend(rest, r)?;
        }
    }
    Ok(rest)
}

pub(super) fn off_key_sel_rs(
    root: *mut c_void,
    rel: *mut c_void,
    lead: i16,
    cap: f64,
) -> Result<f64, SiftError> {
    let rest = off_key_quals(rel, lead)?;
    if rest.is_null() {
        return Ok(1.0f64.min(cap));
    }
    let ri = query::rel_info(rel);
    let rli = query::rel_lists(rel);
    let baserestrict = rli.restrictions;
    let statlist = rli.stats;
    if statlist.is_null() && ri.tuples > 0.0 && ri.rows > 1.0 {
        let n_all = list_len(baserestrict);
        let n_rest = list_len(rest);
        if n_rest == n_all {
            return Ok((ri.rows / ri.tuples).min(cap));
        }
        if n_all - n_rest == 1 {
            let mut lead_sel = -1.0;
            for i in 0..n_all {
                let r = list_nth(baserestrict, i);
                if !list_member_ptr(rest, r) {
                    let rii = query::restrict_info(r);
                    if (rii.flags & 1) == 0 && rii.selectivity > 0.0 && rii.selectivity <= 1.0 {
                        lead_sel = rii.selectivity;
                    }
                    break;
                }
            }
            if lead_sel > 0.0 {
                return Ok(((ri.rows / ri.tuples) / lead_sel).min(1.0).min(cap));
            }
        }
    }
    let mut sa = SiftPbLeafArgs::default();
    sa.u[0] = 1;
    sa.p[0] = root;
    sa.p[1] = rest;
    sa.i[0] = ri.relid as i64;
    backend::core_ops::tail::selectivity(&mut sa)?;
    Ok(sa.d[0].min(cap))
}

pub fn off_key_prune_rs(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    cap: f64,
) -> Result<(f64, f64), SiftError> {
    let lead = lead_heap_att_rs(ix)?;
    let rest = off_key_quals(rel, lead)?;
    let ri = query::rel_info(rel);
    let mut sa = SiftPbLeafArgs::default();
    sa.u[0] = 1;
    sa.p[0] = root;
    sa.p[1] = rest;
    sa.i[0] = ri.relid as i64;
    backend::core_ops::tail::selectivity(&mut sa)?;
    let sel = sa.d[0].min(cap);
    let prune = index_prune_rs(root, rel, ix, rest)?.min(cap);
    Ok((prune, sel))
}

pub fn stat_int_span_rs(
    root: *mut c_void,
    v: *const c_void,
    require_unique: bool,
) -> Result<Option<(i64, i64, f64, bool)>, SiftError> {
    let mut sa = SiftPbLeafArgs::default();
    sa.u[0] = 4; // stat_int_span over MCV + HISTOGRAM
    sa.p[0] = root;
    sa.p[1] = v.cast_mut();
    sa.u[1] = u64::from(require_unique);
    backend::core_ops::tail::stats(&mut sa)?;
    if sa.u[0] != 0 {
        Ok(Some((sa.i[0], sa.i[1], sa.d[0], sa.u[1] != 0)))
    } else {
        Ok(None)
    }
}

pub(super) fn base_lead_att(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    a.i[0] = if a.u[1] != 0 {
        let mut ca = SiftPbLeafArgs::default();
        ca.u[0] = 42; // sift_agg_table_lead(relid)
        ca.u[1] = a.u[0];
        backend::sift_range::op_sift_call(&mut ca)?;
        ca.i[0]
    } else {
        lead_heap_att_rs(a.p[0])? as i64
    };
    Ok(())
}
pub(super) fn join_key_share(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let (sh, keys) = join_key_share_rs(a.p[0], a.p[1], a.i[0] as i16, a.p[2], a.p[3], a.p[4])?;
    a.d[0] = sh;
    if !a.p[5].is_null() {
        // SAFETY: caller provides writable `double *keys`.
        unsafe { *a.p[5].cast::<f64>() = keys };
    }
    Ok(())
}
pub(super) fn stat_int_span(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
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
        backend::core_ops::tail::stats(&mut sa)?;
        a.u[0] = 0;
        a.i[0] = i64::MAX;
        a.i[1] = i64::MIN;
        a.d[0] = sa.d[0];
        a.u[1] = sa.u[0];
    }
    Ok(())
}

pub(super) fn export_lookups_guess(
    r: *mut c_void,
    l: *mut c_void,
    at: *mut c_void,
    lk: *mut c_void,
    n: c_int,
    ir: f64,
) -> Result<f64, SiftError> {
    Ok(lookups_guess_rs(
        r,
        l,
        at.cast(),
        lk.cast(),
        i64::from(n) as usize,
        ir,
    )?)
}

pub(super) fn export_cte_root(r: *mut c_void, t: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(cte_root_rs(r, t))
}

pub(super) fn export_card_leaf(ix: *mut c_void, c: c_int) -> Result<i64, SiftError> {
    Ok(card_leaf_rs(ix, i64::from(c) as i32)? as i64)
}

pub(super) fn export_card_group_est(
    r: *mut c_void,
    l: *mut c_void,
    ix: *mut c_void,
    g: *mut c_void,
    rw: f64,
) -> Result<f64, SiftError> {
    Ok(card_group_estimate_rs(r, l, ix, g, rw)?)
}

pub(super) fn export_group_spill_cost(
    s: *mut c_void,
    nb: *mut f64,
    g: f64,
    r: f64,
) -> Result<f64, SiftError> {
    Ok(group_spill_cost_rs(s, g, r, nb.cast())?)
}

pub(super) fn export_lookup_keys_guess(
    r: *mut c_void,
    l: *mut c_void,
    lk: *mut c_void,
    a: i16,
) -> Result<f64, SiftError> {
    Ok(lookup_keys_guess_rs(r, l, a, lk)?)
}
