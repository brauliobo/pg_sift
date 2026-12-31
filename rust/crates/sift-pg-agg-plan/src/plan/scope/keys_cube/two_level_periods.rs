use super::two_level::{
    AP_RTE_CTE, RTE_KIND_SUBQUERY, ST_CONST, ST_OPEXPR, ST_RTREF, ST_SETOP, addr_ptr, ptr_addr,
    query_plain_select_shape, strip_oj_relids,
};
use super::two_level_union::bms_iter_u64;
use crate::guard::opt_slice_mut;
use crate::plan::abi::scope::CScopePlan;
use crate::plan::consts::{F_DATE_TIMESTAMP, OID_DATE, OID_TIMESTAMP};
use crate::plan::scope::matching::pairs::cte_query;
use crate::plan::scope::periods::window::{compile_window_qual, const_day_int_val, const_interval_val};
use crate::plan::scope::periods::{PgInterval, eval_const_node, period_rel_rows};
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{
    bms_count, bms_is_member, copy_obj, expr_eq, lappend, list_concat, list_len, list_nth, list_nth_int,
    pg_alloc_typed, rel_at, rte_fetch, strip_relabel, tag,
};
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_scope_plan::window::{
    BOUND_UTC_ONLY, BT_EQUAL, BT_GREATER, BT_GREATER_EQUAL, BT_LESS, BT_LESS_EQUAL, GRAIN_MONTH, PG_DATEVAL_NOBEGIN,
    PG_DATEVAL_NOEND, PG_DT_NOBEGIN, PG_DT_NOEND, USECS_PER_DAY, shift_ts_safe, ts_unit_bounds,
};
use sift_vec::scope_plan::ST_FUNCEXPR;

const F_GENERATE_SERIES_TIMESTAMP: u64 = 938;
const MAX_CONST_ROWS: usize = 256;

pub(super) fn eval_to_const(expr: u64) -> Result<Option<u64>, SiftError> {
    let (t, bare) = strip_relabel(expr)?;
    if t == ST_CONST {
        return Ok(Some(bare));
    }
    let folded = ptr_addr(nodes::eval_const(addr_ptr(expr))?);
    let (ft, fbare) = strip_relabel(folded)?;
    if ft == ST_CONST { Ok(Some(fbare)) } else { Ok(None) }
}

pub(super) fn extract_const_rows(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::PgNode,
) -> Result<Option<Vec<Vec<u64>>>, SiftError> {
    if list_len(scope_pg::relation_base(rel)?.1)? != 0 {
        return Ok(None);
    }
    let vlists = period_rel_rows(root, rel)?;
    if vlists != 0 {
        let nr = list_len(vlists)?;
        if !(1..=MAX_CONST_ROWS as i32).contains(&nr) {
            return Ok(None);
        }
        let mut rows = Vec::with_capacity(nr as usize);
        for i in 0..nr {
            let rlist = list_nth(vlists, i)?;
            let nc = list_len(rlist)?;
            let mut row = Vec::with_capacity(nc.max(0) as usize);
            for j in 0..nc {
                let Some(c) = eval_to_const(list_nth(rlist, j)?)? else {
                    return Ok(None);
                };
                row.push(c);
            }
            if row.is_empty() || rows.first().is_some_and(|f: &Vec<u64>| f.len() != row.len()) {
                return Ok(None);
            }
            rows.push(row);
        }
        return Ok(Some(rows));
    }
    if let Some(urows) = extract_union_period_rows(root, rel)? {
        return Ok(Some(urows));
    }
    extract_srf_const_rows(root, rel)
}

fn eval_const_strict(expr: u64) -> Result<Option<u64>, SiftError> {
    let p = addr_ptr(expr);
    if nodes::volatile(p)? != 0 || nodes::subplans(p)? != 0 || nodes::has_param(p.cast())? != 0 {
        return Ok(None);
    }
    let folded = ptr_addr(nodes::eval_const(p)?);
    let (ft, fbare) = strip_relabel(folded)?;
    if ft == ST_CONST {
        return Ok(Some(fbare));
    }
    let ev = eval_const_node(folded, folded)?;
    let (et, ebare) = strip_relabel(ev)?;
    Ok((et == ST_CONST).then_some(ebare))
}

fn make_shifted_time_const(ts: i64, iv: PgInterval, target_ty: u32) -> Result<Option<u64>, SiftError> {
    if shift_ts_safe(ts, iv.month, iv.day, iv.time).is_none() {
        return Ok(None);
    }
    let r =
        cat::tail::timestamp_plus_interval(ts as u64, iv.month as i64 as u64, iv.day as i64 as u64, iv.time as u64)?;
    let c = match target_ty {
        OID_DATE => ptr_addr(cat::make_const(u64::from(OID_DATE), 0, 4, r.1, 1, u64::MAX)?),
        OID_TIMESTAMP => ptr_addr(cat::make_const(u64::from(OID_TIMESTAMP), 0, 8, r.0, 1, u64::MAX)?),
        _ => return Ok(None),
    };
    Ok(Some(c))
}

fn expand_generate_series_months(expr: u64) -> Result<Option<Vec<u64>>, SiftError> {
    let (t, bare) = strip_relabel(expr)?;
    if t != ST_FUNCEXPR {
        return Ok(None);
    }
    let mut fe = nodes::func_expr_fields(bare)?;
    let mut target_ty = OID_TIMESTAMP;
    if fe.1 == u64::from(F_DATE_TIMESTAMP) && list_len(fe.0)? == 1 {
        let (it, ibare) = strip_relabel(list_nth(fe.0, 0)?)?;
        if it != ST_FUNCEXPR {
            return Ok(None);
        }
        fe = nodes::func_expr_fields(ibare)?;
        target_ty = OID_DATE;
    }
    if fe.1 != F_GENERATE_SERIES_TIMESTAMP || list_len(fe.0)? != 3 {
        return Ok(None);
    }
    let Some(c0) = eval_const_strict(list_nth(fe.0, 0)?)? else {
        return Ok(None);
    };
    let Some(c1) = eval_const_strict(list_nth(fe.0, 1)?)? else {
        return Ok(None);
    };
    let Some(c2) = eval_const_strict(list_nth(fe.0, 2)?)? else {
        return Ok(None);
    };
    let k0 = scope_pg::constant(c0, 0)?;
    let k1 = scope_pg::constant(c1, 0)?;
    if k0[0] != 0 || k1[0] != 0 || k0[1] as u32 != OID_TIMESTAMP || k1[1] as u32 != OID_TIMESTAMP {
        return Ok(None);
    }
    let Some(step) = const_interval_val(c2, false)? else {
        return Ok(None);
    };
    if step.month <= 0 || step.day != 0 || step.time != 0 {
        return Ok(None);
    }
    let mut cur = k0[2] as i64;
    let stop = k1[2] as i64;
    let mut out = Vec::new();
    let zero_iv = PgInterval { time: 0, day: 0, month: 0 };
    while cur <= stop {
        if out.len() >= MAX_CONST_ROWS {
            return Ok(None);
        }
        let Some(mc) = make_shifted_time_const(cur, zero_iv, target_ty)? else {
            return Ok(None);
        };
        out.push(mc);
        if shift_ts_safe(cur, step.month, 0, 0).is_none() {
            return Ok(None);
        }
        let next = cat::tail::timestamp_plus_interval(cur as u64, step.month as i64 as u64, 0, 0)?.0 as i64;
        if next <= cur {
            return Ok(None);
        }
        cur = next;
    }
    Ok(Some(out))
}

fn srf_select_shape_ok(parse: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    if parse.is_null() || nodes::volatile(parse)? != 0 || nodes::query_reads_rls(parse)? != 0 {
        return Ok(false);
    }
    let feat = scope_pg::query_features(parse)?;
    let clauses = scope_pg::query_clauses(parse)?;
    let lim = scope_pg::query_limits(parse)?;
    // Allow bit 2 (hasTargetSRFs); reject aggs, window funcs, RLS, distinctOn, sublinks, modifying CTE.
    let reject_mask: u64 = (1 << 0) | (1 << 1) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6);
    Ok((feat.0 & reject_mask) == 0
        && feat.1 == 0
        && feat.2 == 0
        && feat.3 == 0
        && clauses.0.is_null()
        && clauses.1.is_null()
        && clauses.2.is_null()
        && lim.0 == 0
        && lim.1 == 0
        && lim.3 == 0)
}

fn extract_srf_const_rows(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::PgNode,
) -> Result<Option<Vec<Vec<u64>>>, SiftError> {
    let relid = scope_pg::relation_base(rel)?.0 as u32;
    let rte = rte_fetch(root.cast(), relid)?;
    let r0 = scope_pg::range_entry(rte)?;
    if (r0.0 & 0xF) != RTE_KIND_SUBQUERY || (r0.0 & (16 | 32 | 64 | 256)) != 0 {
        return Ok(None);
    }
    let subroot: *mut sift_abi::HostPlannerInfo = addr_ptr(scope_pg::relation_size(rel)?[3]);
    if subroot.is_null() {
        return Ok(None);
    }
    let pq = scope_pg::planner_query(subroot.cast())?;
    if !srf_select_shape_ok(pq.0)? {
        return Ok(None);
    }
    let base = strip_oj_relids(subroot, ptr_addr(pq.1))?;
    if bms_count(base)? != 1 {
        return Ok(None);
    }
    let child_rti = bms_iter_u64(base).next().unwrap_or(-1);
    let child_rel = rel_at(subroot.cast(), child_rti)?;
    if child_rel.is_null() {
        return Ok(None);
    }
    let Some(p_rows) = extract_const_rows(subroot, child_rel)? else {
        return Ok(None);
    };
    let tlist = scope_pg::query_shape(pq.0)?[3];
    let exprs = super::two_level_union::non_resjunk_tlist(tlist)?;
    if exprs.is_empty() {
        return Ok(None);
    }
    let mut out_rows: Vec<Vec<u64>> = Vec::new();
    for p_row in &p_rows {
        let mut row_list = 0u64;
        for &c in p_row {
            row_list = lappend(row_list, c)?;
        }
        let mut base_vals = vec![0u64; exprs.len()];
        let mut srf_col: Option<(usize, Vec<u64>)> = None;
        for (ci, &te) in exprs.iter().enumerate() {
            let mr = cat::cat_ap_var_mut_cb(
                copy_obj(te)?,
                3,
                child_rti as u64,
                0,
                ptr::null_mut(),
                row_list,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
            )?;
            if mr.1 == 0 {
                return Ok(None);
            }
            if let Some(series) = expand_generate_series_months(mr.0)? {
                if srf_col.is_some() {
                    return Ok(None);
                }
                srf_col = Some((ci, series));
            } else if let Some(c) = eval_const_strict(mr.0)? {
                base_vals[ci] = c;
            } else {
                return Ok(None);
            }
        }
        if let Some((sci, series)) = srf_col {
            for val in series {
                if out_rows.len() >= MAX_CONST_ROWS {
                    return Ok(None);
                }
                let mut row = base_vals.clone();
                row[sci] = val;
                out_rows.push(row);
            }
        } else {
            if out_rows.len() >= MAX_CONST_ROWS {
                return Ok(None);
            }
            out_rows.push(base_vals);
        }
    }
    Ok((!out_rows.is_empty()).then_some(out_rows))
}

fn tighten_time_bound(expr: u64, strat_raw: i32, lo_ts: &mut i64, hi_ts: &mut i64) -> Result<bool, SiftError> {
    let Some(c) = eval_to_const(expr)? else {
        return Ok(false);
    };
    let k = scope_pg::constant(c, 0)?;
    if k[0] != 0 {
        return Ok(false);
    }
    let strat = strat_raw & !BOUND_UTC_ONLY;
    let (v_lo, v_hi) = match k[1] as u32 {
        OID_DATE => {
            let d = k[2] as i32;
            if d == PG_DATEVAL_NOBEGIN || d == PG_DATEVAL_NOEND {
                return Ok(false);
            }
            let Some(start) = i64::from(d).checked_mul(USECS_PER_DAY) else {
                return Ok(false);
            };
            let Some(end) = start.checked_add(USECS_PER_DAY - 1) else {
                return Ok(false);
            };
            (start, end)
        }
        OID_TIMESTAMP => {
            let ts = k[2] as i64;
            if ts == PG_DT_NOBEGIN || ts == PG_DT_NOEND {
                return Ok(false);
            }
            (ts, ts)
        }
        _ => return Ok(false),
    };
    match strat {
        BT_GREATER_EQUAL => *lo_ts = (*lo_ts).max(v_lo),
        BT_GREATER => *lo_ts = (*lo_ts).max(v_hi.saturating_add(1)),
        BT_LESS_EQUAL => *hi_ts = (*hi_ts).min(v_hi),
        BT_LESS => *hi_ts = (*hi_ts).min(v_lo.saturating_sub(1)),
        BT_EQUAL => {
            *lo_ts = (*lo_ts).max(v_lo);
            *hi_ts = (*hi_ts).min(v_hi);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

pub(super) fn expected_period_month_consts(
    cand: &CScopePlan,
    period_idx: usize,
) -> Result<Option<Vec<u64>>, SiftError> {
    if !cand.spec.by_month || !cand.spec.ranged {
        return Ok(None);
    }
    let nlo = cand.spec.nlo.max(0) as usize;
    let nhi = cand.spec.nhi.max(0) as usize;
    let lo_list = ptr_addr(cand.lo_exprs);
    let hi_list = ptr_addr(cand.hi_exprs);
    let lo_s = ptr_addr(cand.lo_strats);
    let hi_s = ptr_addr(cand.hi_strats);
    let mut lo_ts = i64::MIN;
    let mut hi_ts = i64::MAX;
    for i in 0..nlo {
        let e = list_nth(lo_list, (period_idx * nlo + i) as c_int)?;
        let st = list_nth_int(lo_s, i as c_int)?;
        if !tighten_time_bound(e, st, &mut lo_ts, &mut hi_ts)? {
            return Ok(None);
        }
    }
    for i in 0..nhi {
        let e = list_nth(hi_list, (period_idx * nhi + i) as c_int)?;
        let st = list_nth_int(hi_s, i as c_int)?;
        if !tighten_time_bound(e, st, &mut lo_ts, &mut hi_ts)? {
            return Ok(None);
        }
    }
    if lo_ts == i64::MIN || hi_ts == i64::MAX || lo_ts > hi_ts {
        return Ok(None);
    }
    let Some((mut cur, _)) = ts_unit_bounds(lo_ts, GRAIN_MONTH) else {
        return Ok(None);
    };
    let Some((end_floor, _)) = ts_unit_bounds(hi_ts, GRAIN_MONTH) else {
        return Ok(None);
    };
    let iv = if cand.spec.has_period_shift && !cand.spec.period_shift.is_null() {
        let Some(&s) = period_shift_slice(cand).get(period_idx) else {
            return Ok(None);
        };
        s
    } else if cand.spec.month_shifted {
        PgInterval { time: cand.spec.shift_time, day: cand.spec.shift_days, month: cand.spec.shift_months }
    } else {
        PgInterval { time: 0, day: 0, month: 0 }
    };
    let mut out = Vec::new();
    while cur <= end_floor {
        if out.len() >= MAX_CONST_ROWS {
            return Ok(None);
        }
        let Some(mc) = make_shifted_time_const(cur, iv, cand.spec.month_type)? else {
            return Ok(None);
        };
        out.push(mc);
        let Some((_, next)) = ts_unit_bounds(cur, GRAIN_MONTH) else {
            return Ok(None);
        };
        cur = next;
    }
    Ok(Some(out))
}

fn period_shift_slice(cand: &CScopePlan) -> &[PgInterval] {
    let n = cand.spec.nperiods.max(0) as usize;
    let pa: *const PgInterval = cand.spec.period_shift.cast();
    // SAFETY: `period_shift` points to `nperiods` PgInterval entries owned by `cand` (or null when `n == 0`).
    unsafe { crate::guard::opt_slice(pa, n) }
}

pub(super) fn period_shifts_eq(a: &CScopePlan, b: &CScopePlan) -> bool {
    let (a_ps, b_ps) = (period_shift_slice(a), period_shift_slice(b));
    a_ps.len() == b_ps.len()
        && a_ps.iter().zip(b_ps.iter()).all(|(x, y)| x.month == y.month && x.day == y.day && x.time == y.time)
}

fn append_list_copy(base: u64, extra: u64) -> Result<u64, SiftError> {
    let mut out = 0u64;
    for i in 0..list_len(base)? {
        out = lappend(out, list_nth(base, i)?)?;
    }
    list_concat(out, extra)
}

pub(super) fn walk_union_all_rtrefs<F>(n: u64, on_rti: &mut F) -> Result<bool, SiftError>
where
    F: FnMut(i32) -> Result<bool, SiftError>,
{
    if n == 0 {
        return Ok(false);
    }
    let t = tag(n)?;
    if t == ST_SETOP {
        let so = nodes::setoperationstmt_op_fields(addr_ptr(n))?;
        if (so[0] & 3) != 3 {
            return Ok(false);
        }
        return Ok(walk_union_all_rtrefs(so[1], on_rti)? && walk_union_all_rtrefs(so[2], on_rti)?);
    }
    if t != ST_RTREF {
        return Ok(false);
    }
    on_rti(nodes::rangetblref_rtindex(n)? as i32)
}

pub(super) fn find_period_rel(
    subroot: *mut sift_abi::HostPlannerInfo,
    rem: u64,
) -> Result<Option<(*mut sift_abi::PgNode, Option<Vec<Vec<u64>>>)>, SiftError> {
    let mut period_rel: *mut sift_abi::PgNode = ptr::null_mut();
    let mut union_rows: Option<Vec<Vec<u64>>> = None;
    for pr in unsafe { sift_pg_base::pg::ast::bms_iter(rem as *const _) } {
        let rel = rel_at(subroot.cast(), pr)?;
        if !rel.is_null() {
            if period_rel_rows(subroot, rel)? > 0 {
                if !period_rel.is_null() {
                    return Ok(None);
                }
                period_rel = rel;
            } else if let Some(urows) = extract_union_period_rows(subroot, rel)? {
                if !period_rel.is_null() {
                    return Ok(None);
                }
                period_rel = rel;
                union_rows = Some(urows);
            }
        }
    }
    if period_rel.is_null() { Ok(None) } else { Ok(Some((period_rel, union_rows))) }
}

fn collect_union_const_rows(q: *mut sift_abi::PgNode, n: u64, rows: &mut Vec<Vec<u64>>) -> Result<bool, SiftError> {
    walk_union_all_rtrefs(n, &mut |rti| {
        if rows.len() >= 16 {
            return Ok(false);
        }
        let rtable = scope_pg::query_shape(q)?[1];
        if rti < 1 || rti > list_len(rtable)? {
            return Ok(false);
        }
        let rte: *mut sift_abi::PgNode = addr_ptr(list_nth(rtable, rti - 1)?);
        let r0 = scope_pg::range_entry(rte)?;
        if (r0.0 & 0xF) != RTE_KIND_SUBQUERY || (r0.0 & (256 | 32 | 16)) != 0 || r0.1 == 0 {
            return Ok(false);
        }
        let arm: *mut sift_abi::PgNode = addr_ptr(r0.1);
        if !query_plain_select_shape(arm, true)? {
            return Ok(false);
        }
        let shape = scope_pg::query_shape(arm)?;
        if shape[2] != 0 {
            let fl = nodes::fromexpr_fromlist_fields(shape[2])?;
            if !fl.0.is_null() || !fl.1.is_null() {
                return Ok(false);
            }
        }
        let tlist = shape[3];
        let nt = list_len(tlist)?;
        let mut row = Vec::with_capacity(nt.max(0) as usize);
        for i in 0..nt {
            let te = list_nth(tlist, i)?;
            let tf = nodes::target_entry_fields(te)?;
            if tf.1 != 0 {
                continue;
            }
            let (et, bare) = strip_relabel(tf.0)?;
            if et == ST_CONST {
                row.push(bare);
            } else {
                let folded = ptr_addr(nodes::eval_const(addr_ptr(tf.0))?);
                let (ft, fbare) = strip_relabel(folded)?;
                if ft != ST_CONST {
                    return Ok(false);
                }
                row.push(fbare);
            }
        }
        if row.is_empty() || rows.first().is_some_and(|first| first.len() != row.len()) {
            return Ok(false);
        }
        rows.push(row);
        Ok(true)
    })
}

/// Extract constant rows from a `UNION ALL` period relation (`RTE_SUBQUERY` or
/// `RTE_CTE`, including outer-level CTEs referenced inside `subroot`).
pub(super) fn extract_union_period_rows(
    subroot: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::PgNode,
) -> Result<Option<Vec<Vec<u64>>>, SiftError> {
    let relid = scope_pg::relation_base(rel)?.0 as u32;
    let rte = rte_fetch(subroot.cast(), relid)?;
    let r0 = scope_pg::range_entry(rte)?;
    let kind = r0.0 & 0xF;
    // Reject lateral (16), security_quals (32), self_reference (64), security_barrier (256).
    if (r0.0 & (16 | 32 | 64 | 256)) != 0 {
        return Ok(None);
    }
    let q = if kind == RTE_KIND_SUBQUERY {
        let sr: *mut sift_abi::PgNode = addr_ptr(scope_pg::relation_size(rel)?[3]);
        if !sr.is_null() { scope_pg::planner_query(sr)?.0 } else { addr_ptr(r0.1) }
    } else if kind == AP_RTE_CTE {
        cte_query(subroot, rte)?
    } else {
        return Ok(None);
    };
    if q.is_null() {
        return Ok(None);
    }
    let setop = scope_pg::query_clauses(q)?.0;
    if setop.is_null() {
        return Ok(None);
    }
    let mut rows = Vec::new();
    if !collect_union_const_rows(q, ptr_addr(setop), &mut rows)? || rows.len() < 2 {
        return Ok(None);
    }
    Ok(Some(rows))
}

/// Compile `fact->joininfo` window predicates against constant rows extracted
/// from a `UNION ALL` period relation, populating `cand.lo_exprs`, `cand.hi_exprs`,
/// `cand.spec.period_labels`, and `cand.spec.nperiods`.
pub(super) unsafe fn compile_union_period_quals(
    cand: *mut CScopePlan,
    period_rel: *mut sift_abi::PgNode,
    rows: &[Vec<u64>],
    period_atts: &[i16],
) -> Result<bool, SiftError> {
    unsafe {
        let pl = &mut *cand;
        if rows.len() < 2 || period_atts.is_empty() {
            return Ok(false);
        }
        let pr_id = scope_pg::relation_base(period_rel)?.0;
        let f_ji = scope_pg::relation_shape(pl.fact.cast())?.2;
        let nji = list_len(f_ji)?;
        let mut ji_clauses: Vec<u64> = Vec::new();
        for i in 0..nji {
            let ri = list_nth(f_ji, i)?;
            let rinfo = nodes::restrict_info_fields(ri)?;
            if bms_is_member(pr_id as i32, rinfo.2)? {
                ji_clauses.push(rinfo.0);
            }
        }
        if ji_clauses.is_empty() {
            return Ok(false);
        }
        let (shared_lo, shared_hi, shared_lo_s, shared_hi_s) =
            (ptr_addr(pl.lo_exprs), ptr_addr(pl.hi_exprs), ptr_addr(pl.lo_strats), ptr_addr(pl.hi_strats));
        let mut lo_acc = 0u64;
        let mut hi_acc = 0u64;
        let mut first_lo_s = 0u64;
        let mut first_hi_s = 0u64;
        let mut labels_list = 0u64;

        for (idx, row) in rows.iter().enumerate() {
            let mut row_list = 0u64;
            for &c in row {
                row_list = lappend(row_list, c)?;
            }
            pl.lo_exprs = ptr::null_mut();
            pl.hi_exprs = ptr::null_mut();
            pl.lo_strats = ptr::null_mut();
            pl.hi_strats = ptr::null_mut();
            for &clause in &ji_clauses {
                let mr = cat::cat_ap_var_mut_cb(
                    clause,
                    3,
                    pr_id,
                    0,
                    ptr::null_mut(),
                    row_list,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                )?;
                if mr.1 == 0 || tag(mr.0)? != ST_OPEXPR {
                    return Ok(false);
                }
                if !compile_window_qual(pl, addr_ptr(mr.0))? {
                    return Ok(false);
                }
            }
            let cur_lo = ptr_addr(pl.lo_exprs);
            let cur_hi = ptr_addr(pl.hi_exprs);
            let cur_lo_s = ptr_addr(pl.lo_strats);
            let cur_hi_s = ptr_addr(pl.hi_strats);
            if idx == 0 {
                first_lo_s = cur_lo_s;
                first_hi_s = cur_hi_s;
            } else if !expr_eq(addr_ptr(cur_lo_s), addr_ptr(first_lo_s))?
                || !expr_eq(addr_ptr(cur_hi_s), addr_ptr(first_hi_s))?
            {
                return Ok(false);
            }
            lo_acc = list_concat(lo_acc, append_list_copy(shared_lo, cur_lo)?)?;
            hi_acc = list_concat(hi_acc, append_list_copy(shared_hi, cur_hi)?)?;

            let mut lbl = 0u64;
            for &att in period_atts {
                let a = usize::try_from(att - 1).ok();
                let Some(c) = a.and_then(|k| row.get(k).copied()) else {
                    return Ok(false);
                };
                lbl = lappend(lbl, c)?;
            }
            labels_list = lappend(labels_list, lbl)?;
        }

        let all_lo_s = append_list_copy(shared_lo_s, first_lo_s)?;
        let all_hi_s = append_list_copy(shared_hi_s, first_hi_s)?;

        pl.lo_exprs = addr_ptr(lo_acc);
        pl.hi_exprs = addr_ptr(hi_acc);
        pl.lo_strats = addr_ptr(all_lo_s);
        pl.hi_strats = addr_ptr(all_hi_s);
        let nlo = list_len(all_lo_s)?;
        let nhi = list_len(all_hi_s)?;
        pl.spec.nlo = nlo;
        pl.spec.nhi = nhi;
        let total = (nlo + nhi).max(0) as usize;
        if total > 0 {
            let buf = pg_alloc_typed::<c_int>(total, false)?;
            let dst = opt_slice_mut(buf, total);
            for i in 0..nlo as usize {
                dst[i] = list_nth_int(all_lo_s, i as c_int)?;
            }
            for i in 0..nhi as usize {
                dst[nlo as usize + i] = list_nth_int(all_hi_s, i as c_int)?;
            }
            pl.spec.bound_strat = buf;
        }
        pl.spec.ranged = nlo > 0 || nhi > 0;
        pl.spec.period_labels = addr_ptr(labels_list);
        pl.spec.nperiods = rows.len() as i32;
        pl.spec.nlabels = period_atts.len() as i32;
        pl.spec.grouped_const = true;
        if !pl.period_shift_var.is_null() {
            let sv = scope_pg::variable(ptr_addr(pl.period_shift_var), 0)?;
            let satt = usize::try_from((sv[1] as i16) - 1).ok();
            let Some(si) = satt else {
                return Ok(false);
            };
            let arr = pg_alloc_typed::<PgInterval>(rows.len(), false)?;
            let dst = opt_slice_mut(arr, rows.len());
            for (i, row) in rows.iter().enumerate() {
                let Some(&c) = row.get(si) else {
                    return Ok(false);
                };
                let iv = const_interval_val(c, pl.period_shift_neg)?.or(const_day_int_val(c, pl.period_shift_neg)?);
                let Some(iv) = iv else {
                    return Ok(false);
                };
                dst[i] = iv;
            }
            pl.spec.period_shift = arr.cast();
            pl.spec.has_period_shift = true;
            pl.spec.month_shifted = true;
        }
        Ok(true)
    }
}
