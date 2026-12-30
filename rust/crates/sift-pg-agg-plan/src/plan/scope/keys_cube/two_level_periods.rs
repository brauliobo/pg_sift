use super::two_level::{
    AP_RTE_CTE, RTE_KIND_SUBQUERY, ST_CONST, ST_OPEXPR, ST_RTREF, ST_SETOP, addr_ptr, ptr_addr,
    query_plain_select_shape,
};
use crate::guard::opt_slice_mut;
use crate::plan::abi::scope::CScopePlan;
use crate::plan::scope::matching::pairs::cte_query;
use crate::plan::scope::periods::period_rel_rows;
use crate::plan::scope::periods::window::{compile_window_qual, const_day_int_val, const_interval_val};
use crate::plan::scope::periods::PgInterval;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{
    bms_is_member, expr_eq, lappend, list_concat, list_len, list_nth, list_nth_int, pg_alloc_typed,
    rel_at, rte_fetch, strip_relabel, tag,
};
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;

pub(super) fn eval_to_const(expr: u64) -> Result<Option<u64>, SiftError> {
    let (t, bare) = strip_relabel(expr)?;
    if t == ST_CONST {
        return Ok(Some(bare));
    }
    let folded = ptr_addr(nodes::eval_const(addr_ptr(expr))?);
    let (ft, fbare) = strip_relabel(folded)?;
    if ft == ST_CONST {
        Ok(Some(fbare))
    } else {
        Ok(None)
    }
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
        if !(1..=16).contains(&nr) {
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
    extract_union_period_rows(root, rel)
}

pub(super) fn period_shifts_eq(
    a: *const sift_abi::handles::Interval,
    b: *const sift_abi::handles::Interval,
    n: usize,
) -> bool {
    let pa: *const PgInterval = a.cast();
    let pb: *const PgInterval = b.cast();
    let (a_ps, b_ps) = unsafe { (crate::guard::opt_slice(pa, n), crate::guard::opt_slice(pb, n)) };
    a_ps.len() == b_ps.len()
        && a_ps
            .iter()
            .zip(b_ps.iter())
            .all(|(x, y)| x.month == y.month && x.day == y.day && x.time == y.time)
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
    if period_rel.is_null() {
        Ok(None)
    } else {
        Ok(Some((period_rel, union_rows)))
    }
}

fn collect_union_const_rows(
    q: *mut sift_abi::PgNode,
    n: u64,
    rows: &mut Vec<Vec<u64>>,
) -> Result<bool, SiftError> {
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
        if !sr.is_null() {
            scope_pg::planner_query(sr)?.0
        } else {
            addr_ptr(r0.1)
        }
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
        let (shared_lo, shared_hi, shared_lo_s, shared_hi_s) = (
            ptr_addr(pl.lo_exprs),
            ptr_addr(pl.hi_exprs),
            ptr_addr(pl.lo_strats),
            ptr_addr(pl.hi_strats),
        );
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
                if !compile_window_qual(cand, addr_ptr(mr.0))? {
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
                let iv = const_interval_val(c, pl.period_shift_neg)?
                    .or(const_day_int_val(c, pl.period_shift_neg)?);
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
