//! Replaces the group-count estimation section of `src/host_pg/plan_bridge_card.c`:
//! `own_quals_sel`, `leaf_values`, `span_groups`, `calendar_groups`,
//! `modulo_groups`, `key_groups`, `mstats_pg_fresh`, and `sift_agg_card_groups`.

use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::{DATEOID, TIMESTAMPOID, TIMESTAMPTZOID, USECS_PER_DAY};

use sift_cost::card_stats::{CARD_MAX_PREDS, card_ndv, card_ndv_multi};
use sift_cost::{card_modulo_groups, card_mstats_pg_fresh};
use sift_host::SiftError;

use crate::agg_plan_ffi::cost::{SiftCardStatsView, SiftColCardStats};

use super::card::{CardQueryBuf, build_card_query, leaf_of, may_leak, strip_relabel};
use super::cost::{card_leaf_value_rs, card_mixed_groups_rs, card_ndistinct_stats_rs};
use super::cost_share::stat_int_span_rs;
use super::qual_fuse::calendar_values_rs;
use super::{
    PBO_BMS, PBO_EXPR_BUILD, PBO_EXPR_EXTRACT, PBO_SELECTIVITY, PBQ_CONST_INFO, PBQ_OP_FUNC_INFO,
    PBQ_PLANNER_INFO, PBQ_PLANNER_REL, PBQ_REL_INFO, PBQ_REL_LISTS, PBQ_RESTRICT_INFO,
    PBQ_VAR_INFO, SiftPbLeafArgs, TAG_CONST, TAG_OPEXPR, TAG_VAR, bms_is_member, bms_next_member,
    list_len, list_nth, node_tag, pb_op, pb_q, pg_copy_object, pg_equal, pg_expr_mut, pg_lappend,
    pg_list_free, pg_list_make1,
};

const SIFT_CSTAT_HAS_RANGE: u16 = 1 << 0;
const SIFT_CSTAT_HAS_NDV: u16 = 1 << 1;
const SIFT_CSTAT_HAS_MSTATS: u16 = 1 << 9;
const SCP_EQ: i32 = 4;
const SCP_IN: i32 = 5;
const SCP_RANGE: i32 = 6;
const F_INT2MOD: u64 = 155;
const F_INT4MOD: u64 = 156;
const F_INT8MOD: u64 = 945;

fn own_quals_sel(root: *mut c_void, rel: *mut c_void, v_attno: i16) -> Result<f64, SiftError> {
    let rli = super::pb_q1(PBQ_REL_LISTS, rel);
    let baserestrict = rli.p[0];
    let mut own: *mut c_void = ptr::null_mut();
    for i in 0..list_len(baserestrict) {
        let ri = list_nth(baserestrict, i);
        let rii = super::pb_q1(PBQ_RESTRICT_INFO, ri);
        let ex = super::pb_op1(PBO_EXPR_EXTRACT, 0, rii.p[0])?;
        let vars = ex.p[0];
        if list_len(vars) == 1 {
            let vi = super::pb_q1(PBQ_VAR_INFO, list_nth(vars, 0));
            if vi.i[0] as i16 == v_attno {
                own = pg_lappend(own, ri)?;
            }
        }
        let _ = pg_list_free(vars);
    }
    let mut sa = SiftPbLeafArgs::default();
    sa.u[0] = 1; // clauselist_selectivity(root, own, 0, JOIN_INNER, NULL)
    sa.p[0] = root;
    sa.p[1] = own;
    sa.i[0] = 0;
    let res = pb_op(PBO_SELECTIVITY, &mut sa);
    let _ = pg_list_free(own);
    res?;
    Ok(sa.d[0])
}

fn leaf_values(cq: &CardQueryBuf, cs: &SiftColCardStats, leaf: i32) -> f64 {
    let span = (cs.max_i64 as f64) - (cs.min_i64 as f64) + 1.0;
    let mut nd = cs.ndv_est;
    for i in 0..cq.npreds {
        let p = &cq.preds[i];
        if p.col != leaf as u16 {
            continue;
        }
        if (p.kind == SCP_EQ || p.kind == SCP_IN) && !p.unknown_len {
            nd = nd.min(cq.val_offsets[i][1] as f64);
        } else if p.kind == SCP_RANGE && (cs.flags & SIFT_CSTAT_HAS_RANGE) != 0 {
            let lo = if p.has_lo {
                (p.lo as f64).max(cs.min_i64 as f64)
            } else {
                cs.min_i64 as f64
            };
            let hi = if p.has_hi {
                (p.hi as f64).min(cs.max_i64 as f64)
            } else {
                cs.max_i64 as f64
            };
            nd *= (hi - lo + 1.0).max(0.0) / span;
        }
    }
    nd
}

fn span_groups(
    root: *mut c_void,
    rel: *mut c_void,
    v_type: u32,
    v_attno: i16,
    e: *const c_void,
    lo: i64,
    hi: i64,
    ndv: f64,
) -> Result<f64, SiftError> {
    let inf = if v_type == DATEOID {
        lo == i32::MIN as i64
            || lo == i32::MAX as i64
            || hi == i32::MIN as i64
            || hi == i32::MAX as i64
    } else {
        lo == i64::MIN || lo == i64::MAX || hi == i64::MIN || hi == i64::MAX
    };
    if inf {
        return Ok(-1.0);
    }
    let span = (hi as f64) - (lo as f64);
    let base_us = if v_type == DATEOID {
        (span + 1.0) * (USECS_PER_DAY as f64)
    } else {
        span
    };
    let n = calendar_values_rs(e, base_us * own_quals_sel(root, rel, v_attno)?)?;
    if n <= 0.0 {
        return Ok(-1.0);
    }
    Ok(if ndv >= 0.0 { n.min(ndv.max(1.0)) } else { n })
}

fn strip_other_vars(
    node: *mut c_void,
    relid: u32,
    ok: &mut bool,
) -> Result<*mut c_void, SiftError> {
    if node.is_null() || !*ok {
        return Ok(node);
    }
    if node_tag(node) == TAG_VAR {
        let vi = super::pb_q1(PBQ_VAR_INFO, node);
        if vi.u[2] != 0 {
            *ok = false;
            return Ok(node);
        }
        if vi.u[0] as u32 == relid {
            return pg_copy_object(node);
        }
        let mut b = SiftPbLeafArgs::default();
        b.u[0] = 2; // makeNullConst(vartype, vartypmod, varcollid)
        b.u[1] = vi.u[1];
        b.i[0] = vi.i[1];
        b.u[2] = vi.u[3];
        pb_op(PBO_EXPR_BUILD, &mut b)?;
        return Ok(b.p[0]);
    }
    pg_expr_mut(node, &mut |child| strip_other_vars(child, relid, ok))
}

fn calendar_groups(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    view: *const SiftCardStatsView,
    e: *const c_void,
    dim_key_rels: *const c_void,
) -> Result<f64, SiftError> {
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let relid = ri.u[1] as u32;

    let ex = super::pb_op1(PBO_EXPR_EXTRACT, 0, e.cast_mut())?;
    let vars = ex.p[0];

    let mut v: *const c_void = ptr::null();
    let mut other_rels: Vec<i32> = Vec::new();
    let mut ok = true;
    for i in 0..list_len(vars) {
        let x = list_nth(vars, i);
        let vi = super::pb_q1(PBQ_VAR_INFO, x);
        if vi.u[2] != 0 {
            ok = false;
            break;
        }
        if vi.u[0] as u32 == relid {
            if !v.is_null() && !pg_equal(v, x)? {
                ok = false;
                break;
            }
            v = x;
        } else {
            let r = vi.u[0] as i32;
            if !other_rels.contains(&r) {
                other_rels.push(r);
            }
        }
    }
    let _ = pg_list_free(vars);
    if !ok || v.is_null() {
        return Ok(-1.0);
    }
    let vi = super::pb_q1(PBQ_VAR_INFO, v.cast_mut());
    let vtype = vi.u[1] as u32;
    let vattno = vi.i[0] as i16;
    if vtype != DATEOID && vtype != TIMESTAMPOID && vtype != TIMESTAMPTZOID {
        return Ok(-1.0);
    }

    let mut scale = 1.0f64;
    let mut cal_e = e;
    if !other_rels.is_empty() {
        let pi = super::pb_q1(PBQ_PLANNER_INFO, root);
        let simple_size = pi.i[0] as i32;
        for &r in &other_rels {
            if r >= simple_size {
                return Ok(-1.0);
            }
            let pr = super::pb_q_i0(PBQ_PLANNER_REL, root, r as i64);
            if pr.p[0].is_null() {
                return Ok(-1.0);
            }
            if !bms_is_member(r, dim_key_rels) {
                let ori = super::pb_q1(PBQ_REL_INFO, pr.p[0]);
                scale *= ori.d[1].max(1.0);
            }
        }
        let mut strip_ok = true;
        cal_e = strip_other_vars(e.cast_mut(), relid, &mut strip_ok)?;
        if !strip_ok {
            return Ok(-1.0);
        }
    }

    let cs_opt = if !view.is_null() {
        let leaf = leaf_of(ix, relid, v)?;
        // SAFETY: `view` is non-null.
        let sv = unsafe { &*view };
        if leaf >= 0 && (leaf as u32) < sv.ncols && !sv.cols.is_null() {
            // SAFETY: `leaf < sv.ncols`.
            Some(unsafe { &*sv.cols.add(leaf as usize) })
        } else {
            None
        }
    } else {
        None
    };

    let g = match cs_opt {
        Some(cs) if (cs.flags & SIFT_CSTAT_HAS_RANGE) != 0 => span_groups(
            root,
            rel,
            vtype,
            vattno,
            cal_e,
            cs.min_i64,
            cs.max_i64,
            if (cs.flags & SIFT_CSTAT_HAS_NDV) != 0 {
                cs.ndv_est
            } else {
                -1.0
            },
        )?,
        _ => {
            if let Some((lo, hi, ndv, isdef)) = stat_int_span_rs(root, v, false)? {
                span_groups(
                    root,
                    rel,
                    vtype,
                    vattno,
                    cal_e,
                    lo,
                    hi,
                    if isdef { -1.0 } else { ndv },
                )?
            } else {
                -1.0
            }
        }
    };
    Ok(if g > 0.0 { g * scale } else { -1.0 })
}

fn modulo_groups(
    rel: *const c_void,
    ix: *const c_void,
    view: *const SiftCardStatsView,
    e: *const c_void,
    rows: f64,
) -> Result<f64, SiftError> {
    if node_tag(e) != TAG_OPEXPR {
        return Ok(-1.0);
    }
    let oi = super::pb_q1(PBQ_OP_FUNC_INFO, e.cast_mut());
    if list_len(oi.p[0]) != 2 || !matches!(oi.u[1], F_INT2MOD | F_INT4MOD | F_INT8MOD) {
        return Ok(-1.0);
    }
    let c = list_nth(oi.p[0], 1);
    if node_tag(c) != TAG_CONST {
        return Ok(-1.0);
    }
    let ci = super::pb_q1(PBQ_CONST_INFO, c);
    if ci.u[1] != 0 {
        return Ok(-1.0);
    }
    let Some(m) = card_leaf_value_rs(ci.u[0] as u32, ci.i[0]) else {
        return Ok(-1.0);
    };
    if m == 0 {
        return Ok(-1.0);
    }
    let ri = super::pb_q1(PBQ_REL_INFO, rel.cast_mut());
    let leaf = leaf_of(ix, ri.u[1] as u32, list_nth(oi.p[0], 0))?;
    // SAFETY: `view` is non-null from caller.
    let sv = unsafe { &*view };
    if leaf < 0 || (leaf as u32) >= sv.ncols || sv.cols.is_null() {
        return Ok(-1.0);
    }
    // SAFETY: `leaf < sv.ncols`.
    let cs = unsafe { &*sv.cols.add(leaf as usize) };
    let values = if (cs.flags & SIFT_CSTAT_HAS_NDV) != 0 {
        card_ndv(cs.ndv_est, (sv.total_live_rows as f64).max(1.0), rows)
    } else {
        -1.0
    };
    Ok(card_modulo_groups(
        values,
        rows,
        (cs.flags & SIFT_CSTAT_HAS_RANGE) != 0,
        cs.min_i64,
        m,
    ))
}

#[allow(clippy::too_many_arguments)]
fn key_groups(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    view: *const SiftCardStatsView,
    cq: &CardQueryBuf,
    e: *const c_void,
    rows: f64,
    dim_key_rels: *const c_void,
) -> Result<f64, SiftError> {
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let relid = ri.u[1] as u32;
    let leaf = if !view.is_null() {
        leaf_of(ix, relid, e)?
    } else {
        -1
    };
    if leaf >= 0 {
        // SAFETY: `view` is non-null.
        let sv = unsafe { &*view };
        if (leaf as u32) < sv.ncols && !sv.cols.is_null() {
            // SAFETY: `leaf < sv.ncols`.
            let cs = unsafe { &*sv.cols.add(leaf as usize) };
            if (cs.flags & SIFT_CSTAT_HAS_NDV) != 0 {
                let vi = super::pb_q1(PBQ_VAR_INFO, e.cast_mut());
                let sel = own_quals_sel(root, rel, vi.i[0] as i16)?;
                return Ok(card_ndv(
                    leaf_values(cq, cs, leaf),
                    ((sv.total_live_rows as f64) * sel).max(1.0),
                    rows,
                ));
            }
        }
        return Ok(-1.0);
    }
    let g = calendar_groups(root, rel, ix, view, e, dim_key_rels)?;
    if g > 0.0 {
        return Ok(g.min(rows));
    }
    if !view.is_null() {
        modulo_groups(rel, ix, view, e, rows)
    } else {
        Ok(-1.0)
    }
}

fn mstats_pg_fresh(
    root: *mut c_void,
    rel: *const c_void,
    ix: *const c_void,
    view: *const SiftCardStatsView,
    group_exprs: *const c_void,
    d: &[f64],
    rows: f64,
) -> Result<bool, SiftError> {
    if d.is_empty() || view.is_null() {
        return Ok(false);
    }
    // SAFETY: `view` is non-null.
    let sv = unsafe { &*view };
    let ri = super::pb_q1(PBQ_REL_INFO, rel.cast_mut());
    let relid = ri.u[1] as u32;
    let mut pg_est = Vec::with_capacity(d.len());
    for i in 0..d.len() {
        let expr = list_nth(group_exprs, i as i32);
        let stripped = strip_relabel(expr)?;
        let leaf = leaf_of(ix, relid, stripped)?;
        if leaf < 0 || (leaf as u32) >= sv.ncols || sv.cols.is_null() {
            return Ok(false);
        }
        // SAFETY: `leaf < sv.ncols`.
        let cs = unsafe { &*sv.cols.add(leaf as usize) };
        if (cs.flags & SIFT_CSTAT_HAS_MSTATS) == 0 {
            return Ok(false);
        }
        let one = pg_list_make1(expr)?;
        let mut eg = SiftPbLeafArgs::default();
        eg.u[0] = 5; // estimate_num_groups(root, one, rows, NULL, NULL)
        eg.p[0] = root;
        eg.p[1] = one;
        eg.d[0] = rows;
        let res = pb_op(PBO_SELECTIVITY, &mut eg);
        let _ = pg_list_free(one);
        res?;
        pg_est.push(eg.d[0]);
    }
    Ok(card_mstats_pg_fresh(
        ri.d[0],
        sv.total_live_rows,
        d,
        &pg_est,
    ))
}

pub(crate) fn card_groups_rs(
    root: *mut c_void,
    rel: *mut c_void,
    ix: *const c_void,
    view: *const SiftCardStatsView,
    group_exprs: *const c_void,
    rows: f64,
) -> Result<f64, SiftError> {
    let nge = list_len(group_exprs) as usize;
    if may_leak(root, rel)? || nge > CARD_MAX_PREDS {
        return Ok(-1.0);
    }
    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let relid = ri.u[1] as u32;

    let mut dim_key_rels: *mut c_void = ptr::null_mut();
    for i in 0..nge {
        let ex = super::pb_op1(PBO_EXPR_EXTRACT, 0, list_nth(group_exprs, i as i32))?;
        let vars = ex.p[0];
        let mut dim_only = !vars.is_null();
        for j in 0..list_len(vars) {
            let vi = super::pb_q1(PBQ_VAR_INFO, list_nth(vars, j));
            if vi.u[2] != 0 || vi.u[0] as u32 == relid {
                dim_only = false;
                break;
            }
        }
        if dim_only {
            for j in 0..list_len(vars) {
                let vi = super::pb_q1(PBQ_VAR_INFO, list_nth(vars, j));
                let mut ba = SiftPbLeafArgs::default();
                ba.u[0] = 0; // bms_add_member
                ba.p[0] = dim_key_rels;
                ba.i[0] = vi.u[0] as i64;
                pb_op(PBO_BMS, &mut ba)?;
                dim_key_rels = ba.p[0];
            }
        }
        let _ = pg_list_free(vars);
    }

    let rli = super::pb_q1(PBQ_REL_LISTS, rel);
    let cq = if !view.is_null() {
        build_card_query(rli.p[0], relid, ix)?
    } else {
        CardQueryBuf::new(1)
    };

    let mut d = vec![-1.0f64; nge];
    let mut known = 0usize;
    let res = (|| -> Result<(), SiftError> {
        for i in 0..nge {
            let stripped = strip_relabel(list_nth(group_exprs, i as i32))?;
            d[i] = key_groups(root, rel, ix, view, &cq, stripped, rows, dim_key_rels)?;
            if d[i] >= 0.0 {
                known += 1;
            }
        }
        Ok(())
    })();
    if !dim_key_rels.is_null() {
        let mut bf = SiftPbLeafArgs::default();
        bf.u[0] = 7; // bms_free
        bf.p[0] = dim_key_rels;
        let _ = pb_op(PBO_BMS, &mut bf);
    }
    let _ = pg_list_free(cq.rest);
    res?;

    if nge > 0 && known == 0 {
        return Ok(-1.0);
    }
    if known < nge {
        return card_mixed_groups_rs(root, group_exprs, &mut d, rows);
    }
    if mstats_pg_fresh(root, rel, ix, view, group_exprs, &d, rows)? {
        return Ok(-1.0);
    }
    if nge > 1 && card_ndistinct_stats_rs(rel) {
        let mut eg = SiftPbLeafArgs::default();
        eg.u[0] = 5;
        eg.p[0] = root;
        eg.p[1] = group_exprs.cast_mut();
        eg.d[0] = rows;
        pb_op(PBO_SELECTIVITY, &mut eg)?;
        return Ok(card_ndv_multi(&d, rows, 0.0).min(eg.d[0]));
    }
    Ok(if nge == 0 {
        1.0
    } else {
        card_ndv_multi(&d, rows, 0.0)
    })
}
