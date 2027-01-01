use super::backend::query;
use super::card::{CardQueryBuf, build_card_query, leaf_of, may_leak, strip_relabel};
use super::core::{CardStatsExt, CardStatsView};
use super::cost::{card_leaf_value_rs, card_mixed_groups_rs, card_ndistinct_stats_rs};
use super::cost_share::stat_int_span_rs;
use super::qual_fuse::calendar_values_rs;
use super::{
    backend, list_first, list_len, list_nth, node_tag, pg_copy_object, pg_equal, pg_expr_mut, pg_lappend, pg_list_free,
    pg_list_make1,
};
use crate::pg::{NodeOpt, PlanIndexOpt, PlanRelOpt, PlanRootOpt};
use crate::plan::consts::{
    SCP_EQ, SCP_IN, SCP_RANGE, SIFT_CSTAT_HAS_MSTATS, SIFT_CSTAT_HAS_NDV, SIFT_CSTAT_HAS_RANGE, TAG_CONST, TAG_OPEXPR,
    TAG_VAR,
};
use crate::plan::cost::model::SiftColCardStats;
use crate::plan::host::client::list_ptrs;
use crate::plan::host::pg;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{DATEOID, TIMESTAMPOID, TIMESTAMPTZOID, USECS_PER_DAY};
use sift_cost::card_stats::{CARD_MAX_PREDS, card_ndv, card_ndv_multi};
use sift_cost::{card_modulo_groups, card_mstats_pg_fresh};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_sys::pg::Node;
const F_INT2MOD: u64 = 155;
const F_INT4MOD: u64 = 156;
const F_INT8MOD: u64 = 945;
fn own_quals_sel(root: PlanRootOpt<'_>, rel: PlanRelOpt<'_>, v_attno: i16) -> Result<f64, SiftError> {
    let rli = query::rel_lists(rel.as_ptr().cast());
    let baserestrict = rli.restrictions;
    let mut own: *mut PgNode = ptr::null_mut();
    for ri in list_ptrs(baserestrict.cast()) {
        let rii = query::restrict_info(ri.cast());
        let ex = backend::run::expression_vars(rii.clause.cast())?;
        let vars = ex;
        if list_len(vars.cast()) == 1 {
            let vi = query::var_info(list_first(vars).cast());
            if vi.attno as i16 == v_attno {
                own = pg_lappend(own, ri)?;
            }
        }
        let _ = pg_list_free(vars.cast());
    }
    let res = pg::clauselist_selectivity(root.as_ptr().cast(), own, 0, 0, core::ptr::null_mut());
    let _ = pg_list_free(own.cast());
    let sa = res?;
    Ok(sa)
}
fn leaf_values(cq: &CardQueryBuf, cs: &SiftColCardStats, leaf: i32) -> f64 {
    let (span, mut nd) = ((cs.max_i64 as f64) - (cs.min_i64 as f64) + 1.0, cs.ndv_est);
    for i in 0..cq.npreds {
        let p = &cq.preds[i];
        if p.col != leaf as u16 {
            continue;
        }
        if (p.kind == SCP_EQ || p.kind == SCP_IN) && !p.unknown_len {
            nd = nd.min(cq.val_offsets[i][1] as f64);
        } else if p.kind == SCP_RANGE && (cs.flags & SIFT_CSTAT_HAS_RANGE) != 0 {
            let lo = if p.has_lo { (p.lo as f64).max(cs.min_i64 as f64) } else { cs.min_i64 as f64 };
            let hi = if p.has_hi { (p.hi as f64).min(cs.max_i64 as f64) } else { cs.max_i64 as f64 };
            nd *= (hi - lo + 1.0).max(0.0) / span;
        }
    }
    nd
}
fn span_groups(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    v_type: u32,
    v_attno: i16,
    e: NodeOpt<'_>,
    lo: i64,
    hi: i64,
    ndv: f64,
) -> Result<f64, SiftError> {
    let inf = if v_type == DATEOID {
        lo == i32::MIN as i64 || lo == i32::MAX as i64 || hi == i32::MIN as i64 || hi == i32::MAX as i64
    } else {
        lo == i64::MIN || lo == i64::MAX || hi == i64::MIN || hi == i64::MAX
    };
    if inf {
        return Ok(-1.0);
    }
    let span = (hi as f64) - (lo as f64);
    let base_us = if v_type == DATEOID { (span + 1.0) * (USECS_PER_DAY as f64) } else { span };
    let n = calendar_values_rs(
        unsafe { PgRef::from_raw(e.as_ptr().cast()) },
        base_us * own_quals_sel(root, rel, v_attno)?,
    )?;
    if n <= 0.0 {
        return Ok(-1.0);
    }
    Ok(if ndv >= 0.0 { n.min(ndv.max(1.0)) } else { n })
}
fn strip_other_vars(node: NodeOpt<'_>, relid: u32, ok: &mut bool) -> Result<*mut PgNode, SiftError> {
    if node.is_none() || !*ok {
        return Ok(node.as_ptr().cast());
    }
    if node_tag(node.as_ptr().cast()) == TAG_VAR {
        let vi = query::var_info(node.as_ptr().cast());
        if vi.levelsup != 0 {
            *ok = false;
            return Ok(node.as_ptr().cast());
        }
        if vi.varno as u32 == relid {
            return pg_copy_object(node.as_ptr().cast_const().cast());
        }
        return Ok(crate::plan::host::pg::null_const(vi.typid, vi.typmod, vi.collation)?);
    }
    pg_expr_mut(node, &mut |child| strip_other_vars(unsafe { PgRef::from_raw(child.cast()) }, relid, ok))
}
fn calendar_groups(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    view: Option<CardStatsView<'_>>,
    e: NodeOpt<'_>,
    dim_key_rels: PgSet<'_>,
) -> Result<f64, SiftError> {
    let ri = query::rel_info(rel.as_ptr().cast());
    let relid = ri.relid as u32;
    let ex = backend::run::expression_vars(e.as_ptr())?;
    let vars = ex;
    let mut v: *const PgNode = ptr::null();
    let mut other_rels: Vec<i32> = Vec::new();
    let mut ok = true;
    for x in list_ptrs(vars) {
        let vi = query::var_info(x.cast());
        if vi.levelsup != 0 {
            ok = false;
            break;
        }
        if vi.varno as u32 == relid {
            if !v.is_null() && !pg_equal(v, x)? {
                ok = false;
                break;
            }
            v = x;
        } else {
            let r = vi.varno as i32;
            if !other_rels.contains(&r) {
                other_rels.push(r);
            }
        }
    }
    let _ = pg_list_free(vars.cast());
    if !ok || v.is_null() {
        return Ok(-1.0);
    }
    let vi = query::var_info(v.cast());
    let vtype = vi.typid as u32;
    let vattno = vi.attno as i16;
    if vtype != DATEOID && vtype != TIMESTAMPOID && vtype != TIMESTAMPTZOID {
        return Ok(-1.0);
    }
    let mut scale = 1.0f64;
    let mut cal_e = e.as_ptr().cast_const();
    if !other_rels.is_empty() {
        let pi = query::planner_info(root.as_ptr());
        let simple_size = pi.array_size as i32;
        for &r in &other_rels {
            if r >= simple_size {
                return Ok(-1.0);
            }
            let pr = query::planner_rel(root.as_ptr(), r as i64);
            if pr.is_null() {
                return Ok(-1.0);
            }
            if r < 0 || !dim_key_rels.contains(r as u32) {
                let ori = query::rel_info(pr.cast());
                scale *= ori.rows.max(1.0);
            }
        }
        let mut strip_ok = true;
        cal_e = strip_other_vars(e, relid, &mut strip_ok)?.cast();
        if !strip_ok {
            return Ok(-1.0);
        }
    }
    let cs_opt = if let Some(sv) = view {
        let leaf = leaf_of(ix.as_ptr(), relid, v.cast())?;
        sv.leaf_stats(leaf)?
    } else {
        None
    };
    let g = match cs_opt {
        Some(cs) if (cs.flags & SIFT_CSTAT_HAS_RANGE) != 0 => span_groups(
            root,
            rel,
            vtype,
            vattno,
            unsafe { PgRef::from_raw(cal_e.cast()) },
            cs.min_i64,
            cs.max_i64,
            if (cs.flags & SIFT_CSTAT_HAS_NDV) != 0 { cs.ndv_est } else { -1.0 },
        )?,
        _ => {
            if let Some((lo, hi, ndv, isdef)) = stat_int_span_rs(root, unsafe { PgRef::from_raw(v) }, false)? {
                span_groups(
                    root,
                    rel,
                    vtype,
                    vattno,
                    unsafe { PgRef::from_raw(cal_e.cast()) },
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
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    sv: CardStatsView<'_>,
    e: NodeOpt<'_>,
    rows: f64,
) -> Result<f64, SiftError> {
    if node_tag(e.as_ptr().cast()) != TAG_OPEXPR {
        return Ok(-1.0);
    }
    let oi = query::tail::op_func_info(e.as_ptr().cast());
    if list_len(oi.args) != 2 || !matches!(oi.function, F_INT2MOD | F_INT4MOD | F_INT8MOD) {
        return Ok(-1.0);
    }
    let c = list_nth(oi.args, 1);
    if node_tag(c.cast()) != TAG_CONST {
        return Ok(-1.0);
    }
    let ci = query::const_info(c.cast());
    if ci.is_null != 0 {
        return Ok(-1.0);
    }
    let Some(m) = card_leaf_value_rs(ci.typid as u32, ci.integer) else {
        return Ok(-1.0);
    };
    if m == 0 {
        return Ok(-1.0);
    }
    let ri = query::rel_info(rel.as_ptr().cast());
    let leaf = leaf_of(ix.as_ptr(), ri.relid as u32, list_first(oi.args).cast())?;
    let Some(cs) = sv.leaf_stats(leaf)? else {
        return Ok(-1.0);
    };
    let values = if (cs.flags & SIFT_CSTAT_HAS_NDV) != 0 {
        card_ndv(cs.ndv_est, (sv.get().total_live_rows as f64).max(1.0), rows)
    } else {
        -1.0
    };
    Ok(card_modulo_groups(values, rows, (cs.flags & SIFT_CSTAT_HAS_RANGE) != 0, cs.min_i64, m))
}
fn key_groups(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    view: Option<CardStatsView<'_>>,
    cq: &CardQueryBuf,
    e: NodeOpt<'_>,
    rows: f64,
    dim_key_rels: PgSet<'_>,
) -> Result<f64, SiftError> {
    let ri = query::rel_info(rel.as_ptr().cast());
    let relid = ri.relid as u32;
    if let Some(sv) = view {
        let leaf = leaf_of(ix.as_ptr(), relid, e.as_ptr())?;
        if leaf >= 0 {
            if let Some(cs) = sv.leaf_stats(leaf)?
                && (cs.flags & SIFT_CSTAT_HAS_NDV) != 0
            {
                let vi = query::var_info(e.as_ptr().cast());
                let sel = own_quals_sel(root, rel, vi.attno as i16)?;
                return Ok(card_ndv(
                    leaf_values(cq, cs, leaf),
                    ((sv.get().total_live_rows as f64) * sel).max(1.0),
                    rows,
                ));
            }
            return Ok(-1.0);
        }
    }
    let g = calendar_groups(root, rel, ix, view, e, dim_key_rels)?;
    if g > 0.0 {
        return Ok(g.min(rows));
    }
    if let Some(sv) = view { modulo_groups(rel, ix, sv, e, rows) } else { Ok(-1.0) }
}
fn mstats_pg_fresh(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    view: Option<CardStatsView<'_>>,
    group_exprs: PgListRef<'_, Node>,
    d: &[f64],
    rows: f64,
) -> Result<bool, SiftError> {
    let Some(sv) = view else {
        return Ok(false);
    };
    if d.is_empty() {
        return Ok(false);
    }
    let ri = query::rel_info(rel.as_ptr().cast());
    let relid = ri.relid as u32;
    let mut pg_est = Vec::with_capacity(d.len());
    for expr in group_exprs.iter().flatten().take(d.len()) {
        let stripped = strip_relabel(expr.as_ptr().cast())?;
        let leaf = leaf_of(ix.as_ptr(), relid, stripped)?;
        let Some(cs) = sv.leaf_stats(leaf)? else {
            return Ok(false);
        };
        if (cs.flags & SIFT_CSTAT_HAS_MSTATS) == 0 {
            return Ok(false);
        }
        let one = pg_list_make1(expr.as_ptr().cast())?;
        let res = pg::estimate_groups(root.as_ptr().cast(), one, rows);
        let _ = pg_list_free(one.cast());
        let eg = res?;
        pg_est.push(eg);
    }
    Ok(card_mstats_pg_fresh(ri.tuples, sv.get().total_live_rows, d, &pg_est))
}
pub fn card_groups_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    view: Option<CardStatsView<'_>>,
    group_exprs: PgListRef<'_, Node>,
    rows: f64,
) -> Result<f64, SiftError> {
    let nge = group_exprs.len();
    if may_leak(root.as_ptr(), rel.as_ptr())? || nge > CARD_MAX_PREDS {
        return Ok(-1.0);
    }
    let ri = query::rel_info(rel.as_ptr().cast());
    let relid = ri.relid as u32;
    let mut dim_key_rels: *mut sift_abi::PgBitmapset = ptr::null_mut();
    for expr in group_exprs.iter().flatten() {
        let ex = backend::run::expression_vars(expr.as_ptr().cast())?;
        let vars = ex;
        let mut dim_only = !vars.is_null();
        for item in list_ptrs(vars) {
            let vi = query::var_info(item.cast());
            if vi.levelsup != 0 || vi.varno as u32 == relid {
                dim_only = false;
                break;
            }
        }
        if dim_only {
            for item in list_ptrs(vars) {
                let vi = query::var_info(item.cast());
                let ba = pg::bms_add_member(dim_key_rels.cast(), vi.varno as i64)?;
                dim_key_rels = ba.cast();
            }
        }
        let _ = pg_list_free(vars.cast());
    }
    let rli = query::rel_lists(rel.as_ptr().cast());
    let cq =
        if view.is_some() { build_card_query(rli.restrictions, relid, ix.as_ptr())? } else { CardQueryBuf::new(1) };
    let mut d = vec![-1.0f64; nge];
    let mut known = 0usize;
    let dim_set = unsafe { PgSet::from_raw(dim_key_rels.cast()) };
    let res = (|| -> Result<(), SiftError> {
        for (slot, expr) in d.iter_mut().zip(group_exprs.iter().flatten()) {
            let stripped = strip_relabel(expr.as_ptr().cast())?;
            *slot = key_groups(root, rel, ix, view, &cq, unsafe { PgRef::from_raw(stripped) }, rows, dim_set)?;
            if *slot >= 0.0 {
                known += 1;
            }
        }
        Ok(())
    })();
    if !dim_key_rels.is_null() {
        let _ = pg::bms_free(dim_key_rels.cast());
    }
    let _ = pg_list_free(cq.rest.cast());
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
        let eg = pg::estimate_groups(root.as_ptr().cast(), group_exprs.as_ptr().cast(), rows)?;
        return Ok(card_ndv_multi(&d, rows, 0.0).min(eg));
    }
    Ok(if nge == 0 { 1.0 } else { card_ndv_multi(&d, rows, 0.0) })
}
