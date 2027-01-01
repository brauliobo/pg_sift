use super::card::{CardQueryBuf, build_card_query, const_integer, leaf_of, may_leak};
use super::core::{CardStatsExt, CardStatsView};
use super::cost::{card_leaf_value_rs, card_mixed_groups_rs, card_ndistinct_stats_rs};
use super::cost_share::stat_int_span_rs;
use super::qual_fuse::calendar_values_rs;
use super::{Expr, backend, opt_abi, pg_equal, pg_expr_mut, pg_lappend_ref, pg_list_free, pg_list_make1, sys_ref};
use crate::pg::{PlanIndexOpt, PlanRelOpt, PlanRootOpt};
use crate::plan::consts::{SCP_EQ, SCP_IN, SCP_RANGE, SIFT_CSTAT_HAS_MSTATS, SIFT_CSTAT_HAS_NDV, SIFT_CSTAT_HAS_RANGE};
use crate::plan::cost::model::SiftColCardStats;
use crate::plan::host::pg;
use core::ptr;
use sift_abi::pg::{DATEOID, TIMESTAMPOID, TIMESTAMPTZOID, USECS_PER_DAY};
use sift_cost::card_stats::{CARD_MAX_PREDS, card_ndv, card_ndv_multi};
use sift_cost::{card_modulo_groups, card_mstats_pg_fresh};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_base::pg::exprs::unrelabeled;
use sift_pg_sys::pg::{self as sys, Node, NodeTag};
const F_INT2MOD: u64 = 155;
const F_INT4MOD: u64 = 156;
const F_INT8MOD: u64 = 945;
/// The variables of an expression, as a new list.
fn variables<'a>(expr: Expr<'a>) -> Result<PgListRef<'a, Node>, SiftError> {
    let vars = backend::run::expression_vars(expr.as_ptr().cast())?;
    // SAFETY: the variables are a new list of nodes in the planner context.
    Ok(unsafe { PgListRef::from_raw(vars.cast()) })
}
fn own_quals_sel(root: PlanRootOpt<'_>, rel: PlanRelOpt<'_>, v_attno: i16) -> Result<f64, SiftError> {
    let restrictions = sys_ref(rel).map_or(PgListRef::NIL, |rel| rel.baserestrictinfo());
    let mut own = PgListRef::NIL;
    for restriction in restrictions.of::<sys::RestrictInfo>() {
        let vars = variables(restriction.clause())?;
        let var = vars.get(0).filter(|_| vars.len() == 1).and_then(PgRef::cast::<sys::Var>);
        if var.is_some_and(|var| var.varattno() == v_attno) {
            own = pg_lappend_ref(own, Some(restriction.node()))?;
        }
        let _ = pg_list_free(vars.as_ptr().cast());
    }
    let res = pg::clauselist_selectivity(root.as_ptr().cast(), own.as_ptr().cast(), 0, 0, core::ptr::null_mut());
    let _ = pg_list_free(own.as_ptr().cast());
    res
}
fn leaf_values(cq: &CardQueryBuf<'_>, cs: &SiftColCardStats, leaf: i32) -> f64 {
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
    var: PgRef<'_, sys::Var>,
    e: Expr<'_>,
    lo: i64,
    hi: i64,
    ndv: f64,
) -> Result<f64, SiftError> {
    let v_type = var.vartype();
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
    let n = calendar_values_rs(e, base_us * own_quals_sel(root, rel, var.varattno())?)?;
    if n <= 0.0 {
        return Ok(-1.0);
    }
    Ok(if ndv >= 0.0 { n.min(ndv.max(1.0)) } else { n })
}
fn strip_other_vars<'a>(node: super::Expr<'a>, relid: u32, ok: &mut bool) -> Result<super::Expr<'a>, SiftError> {
    if node.is_none() || !*ok {
        return Ok(node);
    }
    if let Some(var) = node.and_then(PgRef::cast::<sys::Var>) {
        if var.varlevelsup() != 0 {
            *ok = false;
            return Ok(node);
        }
        if var.varno() as u32 == relid {
            return super::pg_copy_ref(node);
        }
        let value =
            crate::plan::host::pg::null_const(var.vartype().into(), var.vartypmod().into(), var.varcollid().into())?;
        return Ok(unsafe { PgRef::from_raw(value.cast()) });
    }
    pg_expr_mut(node, &mut |child| strip_other_vars(child, relid, ok))
}
/// The one variable of the relation in `expr`, and the other relations it reads.
fn own_variable<'a>(expr: Expr<'a>, relid: u32) -> Result<Option<(PgRef<'a, sys::Var>, Vec<u32>)>, SiftError> {
    let vars = variables(expr)?;
    let mut own: Option<PgRef<'a, sys::Var>> = None;
    let mut others: Vec<u32> = Vec::new();
    let mut ok = true;
    for var in vars.of::<sys::Var>() {
        if var.varlevelsup() != 0 {
            ok = false;
            break;
        }
        let varno = var.varno() as u32;
        if varno != relid {
            if !others.contains(&varno) {
                others.push(varno);
            }
        } else if let Some(seen) = own
            && !pg_equal(seen.as_ptr().cast(), var.as_ptr().cast())?
        {
            ok = false;
            break;
        } else {
            own = Some(var);
        }
    }
    let _ = pg_list_free(vars.as_ptr().cast());
    Ok(own.filter(|_| ok).map(|var| (var, others)))
}
fn calendar_groups(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    view: Option<CardStatsView<'_>>,
    e: Expr<'_>,
    dim_key_rels: PgSet<'_>,
) -> Result<f64, SiftError> {
    let relid = sys_ref(rel).map_or(0, |rel| rel.relid());
    let Some((var, other_rels)) = own_variable(e, relid)? else {
        return Ok(-1.0);
    };
    let vtype = var.vartype();
    if vtype != DATEOID && vtype != TIMESTAMPOID && vtype != TIMESTAMPTZOID {
        return Ok(-1.0);
    }
    let mut scale = 1.0f64;
    let mut cal_e = e;
    if !other_rels.is_empty() {
        let planner = sys_ref(root);
        for &r in &other_rels {
            let Some(other) = planner.and_then(|planner| planner.rel(r)) else {
                return Ok(-1.0);
            };
            if !dim_key_rels.contains(r) {
                scale *= other.rows().max(1.0);
            }
        }
        let mut strip_ok = true;
        cal_e = strip_other_vars(e, relid, &mut strip_ok)?;
        if !strip_ok {
            return Ok(-1.0);
        }
    }
    let node = Some(var.node());
    let cs_opt = match view {
        Some(sv) => sv.leaf_stats(leaf_of(ix, relid, node)?)?,
        None => None,
    };
    let g = match cs_opt {
        Some(cs) if (cs.flags & SIFT_CSTAT_HAS_RANGE) != 0 => {
            let ndv = if (cs.flags & SIFT_CSTAT_HAS_NDV) != 0 { cs.ndv_est } else { -1.0 };
            span_groups(root, rel, var, cal_e, cs.min_i64, cs.max_i64, ndv)?
        }
        _ => match stat_int_span_rs(root, opt_abi(node), false)? {
            Some((lo, hi, ndv, isdef)) => span_groups(root, rel, var, cal_e, lo, hi, if isdef { -1.0 } else { ndv })?,
            None => -1.0,
        },
    };
    Ok(if g > 0.0 { g * scale } else { -1.0 })
}
fn modulo_groups(
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    sv: CardStatsView<'_>,
    e: Expr<'_>,
    rows: f64,
) -> Result<f64, SiftError> {
    let Some(op) = e.and_then(PgRef::cast::<sys::OpExpr>).filter(|op| op.tag() == NodeTag::T_OpExpr) else {
        return Ok(-1.0);
    };
    let args = op.args();
    if args.len() != 2 || !matches!(u64::from(op.opfuncid()), F_INT2MOD | F_INT4MOD | F_INT8MOD) {
        return Ok(-1.0);
    }
    let Some(divisor) = args.get(1).and_then(PgRef::cast::<sys::Const>).filter(|k| !k.constisnull()) else {
        return Ok(-1.0);
    };
    let Some(m) = card_leaf_value_rs(divisor.consttype(), const_integer(divisor)) else {
        return Ok(-1.0);
    };
    if m == 0 {
        return Ok(-1.0);
    }
    let relid = sys_ref(rel).map_or(0, |rel| rel.relid());
    let leaf = leaf_of(ix, relid, args.get(0))?;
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
    cq: &CardQueryBuf<'_>,
    e: Expr<'_>,
    rows: f64,
    dim_key_rels: PgSet<'_>,
) -> Result<f64, SiftError> {
    let relid = sys_ref(rel).map_or(0, |rel| rel.relid());
    if let Some(sv) = view {
        let leaf = leaf_of(ix, relid, e)?;
        if leaf >= 0 {
            if let Some(cs) = sv.leaf_stats(leaf)?
                && (cs.flags & SIFT_CSTAT_HAS_NDV) != 0
            {
                let attno = e.and_then(PgRef::cast::<sys::Var>).map_or(0, |var| var.varattno());
                let sel = own_quals_sel(root, rel, attno)?;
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
    let (relid, tuples) = sys_ref(rel).map_or((0, 0.0), |rel| (rel.relid(), rel.tuples()));
    let mut pg_est = Vec::with_capacity(d.len());
    for expr in group_exprs.iter().flatten().take(d.len()) {
        let leaf = leaf_of(ix, relid, unrelabeled(expr))?;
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
    Ok(card_mstats_pg_fresh(tuples, sv.get().total_live_rows, d, &pg_est))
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
    if may_leak(root, rel)? || nge > CARD_MAX_PREDS {
        return Ok(-1.0);
    }
    let relid = sys_ref(rel).map_or(0, |rel| rel.relid());
    let mut dim_key_rels: *mut sift_abi::PgBitmapset = ptr::null_mut();
    for expr in group_exprs.iter().flatten() {
        let vars = variables(Some(expr))?;
        let other = |var: PgRef<'_, sys::Var>| var.varlevelsup() == 0 && var.varno() as u32 != relid;
        if !vars.is_empty() && vars.of::<sys::Var>().all(other) {
            for var in vars.of::<sys::Var>() {
                dim_key_rels = pg::bms_add_member(dim_key_rels.cast(), var.varno().into())?.cast();
            }
        }
        let _ = pg_list_free(vars.as_ptr().cast());
    }
    let cq = if let (Some(_), Some(rel)) = (view, sys_ref(rel)) {
        build_card_query(rel.baserestrictinfo(), relid, ix)?
    } else {
        CardQueryBuf::new(1)
    };
    let mut d = vec![-1.0f64; nge];
    let mut known = 0usize;
    let dim_set = unsafe { PgSet::from_raw(dim_key_rels.cast()) };
    let res = (|| -> Result<(), SiftError> {
        for (slot, expr) in d.iter_mut().zip(group_exprs.iter().flatten()) {
            *slot = key_groups(root, rel, ix, view, &cq, unrelabeled(expr), rows, dim_set)?;
            if *slot >= 0.0 {
                known += 1;
            }
        }
        Ok(())
    })();
    if !dim_key_rels.is_null() {
        let _ = pg::bms_free(dim_key_rels.cast());
    }
    let _ = pg_list_free(cq.rest.as_ptr().cast());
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
