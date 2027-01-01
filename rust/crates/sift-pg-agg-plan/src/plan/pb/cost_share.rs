use super::card::const_array_len_rs;
use super::cost::{cte_root_rs, lookup_keys_guess_rs, relation_subroot};
use super::price::{index_prune_rs, lead_heap_att_rs};
use super::{Expr, RelOpt, backend, pg_lappend_ref, sys_ref, typed};
use crate::pg::{NodeOpt, PlanIndexOpt, PlanRelOpt, PlanRootOpt};
use crate::plan::consts::{F_EQSEL, FIRST_LOW_INVALID_HEAP_ATT, LIMIT_OPTION_COUNT, RELOPT_BASEREL, RELOPT_JOINREL};
use crate::plan::host::pg;
use crate::plan::pb::range::range_join_strip_var;
use sift_abi::pg::{INT4OID, INT8OID};
use sift_host::SiftError;
use sift_pg_base::pg::PgBox;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg::{self as sys, Node, NodeTag, RTEKind};
fn same_var(n: Expr<'_>, vno: u32, vatt: i16) -> bool {
    range_join_strip_var(n).is_some_and(|var| var.varno() as u32 == vno && var.varattno() == vatt)
}
/// The clause of a restriction that fixes the variable to constants, and how many.
fn const_keys_clause(
    restriction: PgRef<'_, sys::RestrictInfo>,
    vno: u32,
    vatt: i16,
) -> Result<Option<(PgRef<'_, sys::Node>, f64)>, SiftError> {
    let Some(clause) = restriction.clause() else {
        return Ok(None);
    };
    let mut keys = 0.0;
    if let Some(op) = clause.cast::<sys::OpExpr>().filter(|op| op.tag() == NodeTag::T_OpExpr) {
        let args = op.args();
        if args.len() == 2
            && pg::operator_info(op.opno().into())?.restriction == F_EQSEL
            && same_var(args.get(0), vno, vatt)
            && args.get(1).and_then(PgRef::cast::<sys::Const>).is_some_and(|k| !k.constisnull())
        {
            keys = 1.0;
        }
    } else if let Some(op) = clause.cast::<sys::ScalarArrayOpExpr>() {
        let args = op.args();
        if op.use_or()
            && pg::operator_info(op.opno().into())?.restriction == F_EQSEL
            && same_var(args.get(0), vno, vatt)
        {
            keys = const_array_len_rs(args.get(1))? as f64;
        }
    }
    Ok((keys > 0.0).then_some((clause, keys)))
}
fn cte_keys_clause<'a>(
    root: PlanRootOpt<'a>,
    dim: PlanRelOpt<'a>,
    resno: i16,
    fvar: NodeOpt<'a>,
) -> Result<Option<(PgRef<'a, sys::Node>, f64)>, SiftError> {
    let Some(target) = sys_ref(dim).filter(|rel| u64::from(rel.reloptkind().0) == RELOPT_BASEREL) else {
        return Ok(None);
    };
    let rte = sys_ref(root).and_then(|p| p.rte(target.relid()));
    let Some(rte) = rte.filter(|rte| rte.rtekind() == RTEKind::RTE_CTE) else {
        return Ok(None);
    };
    let Some(body) = sys_ref(cte_root_rs(root, Some(rte))) else {
        return Ok(None);
    };
    let Some(parse) = body.parse().filter(|parse| parse.set_operations().is_none()) else {
        return Ok(None);
    };
    let entry = pg::ast_tle_by_resno(parse.target_list().as_ptr().cast(), resno as i64);
    // SAFETY: the entry is NULL or one of the target list.
    let entry = unsafe { PgRef::<sys::TargetEntry>::from_raw(entry.cast()) };
    let Some(var) = range_join_strip_var(entry.and_then(|entry| entry.expr())) else {
        return Ok(None);
    };
    let ftype = typed::<sys::Var>(fvar).map_or(0, |fvar| fvar.vartype());
    let varno = var.varno() as u32;
    if varno as i32 >= body.simple_rel_array_size() || var.vartype() != ftype {
        return Ok(None);
    }
    let Some(rel) = body.rel(varno) else {
        return Ok(None);
    };
    for restriction in rel.baserestrictinfo().of::<sys::RestrictInfo>() {
        if let Some((clause, keys)) = const_keys_clause(restriction, varno, var.varattno())? {
            let copy = PgBox::copy_of(clause)?;
            let node = copy.view();
            let args = match node.cast::<sys::OpExpr>() {
                Some(op) => op.args(),
                None => node.cast::<sys::ScalarArrayOpExpr>().map_or(PgListRef::NIL, |op| op.args()),
            };
            let fcopy = super::pg_copy_object(fvar.as_ptr())?;
            crate::plan::host::client::list_replace(args.as_ptr().cast(), 0, fcopy);
            let copy = Some(copy.share());
            return Ok(copy.map(|copy| (copy, keys)));
        }
    }
    Ok(None)
}
/// The smallest LIMIT of the subqueries under a relation; -1 when there is none.
fn subquery_limit(root: PlanRootOpt<'_>, rel: RelOpt<'_>) -> f64 {
    let Some(rel) = rel else {
        return -1.0;
    };
    let kind = u64::from(rel.reloptkind().0);
    if kind == RELOPT_JOINREL {
        let mut best = -1.0f64;
        for r in rel.relids() {
            let sub_lim = subquery_limit(root, sys_ref(root).and_then(|p| p.rel(r)));
            if sub_lim >= 0.0 && (best < 0.0 || sub_lim < best) {
                best = sub_lim;
            }
        }
        return best;
    }
    if kind != RELOPT_BASEREL {
        return -1.0;
    }
    let sub = sys_ref(relation_subroot(root, Some(rel), rel.relid()));
    let Some(parse) = sub.and_then(|sub| sub.parse()) else {
        return -1.0;
    };
    if u64::from(parse.limit_option().0) != LIMIT_OPTION_COUNT {
        return -1.0;
    }
    let Some(limit) = parse.limit_count().and_then(PgRef::cast::<sys::Const>) else {
        return -1.0;
    };
    if limit.constisnull() || (limit.consttype() != INT8OID && limit.consttype() != INT4OID) {
        return -1.0;
    }
    let value = super::card::const_integer(limit);
    if value >= 0 { value as f64 } else { -1.0 }
}
pub(super) fn join_key_share_rs(
    root: PlanRootOpt<'_>,
    fact: PlanRelOpt<'_>,
    lead: i16,
    fvar: NodeOpt<'_>,
    dim: PlanRelOpt<'_>,
    dvar: NodeOpt<'_>,
) -> Result<(f64, f64), SiftError> {
    let attno = |var| typed::<sys::Var>(var).map_or(0, |var| var.varattno());
    let (fatt, datt) = (attno(fvar), attno(dvar));
    if lead == 0 || fatt != lead {
        return Ok((1.0, 0.0));
    }
    if let Some((clause, keys)) = cte_keys_clause(root, dim, datt, fvar)? {
        let frelid = sys_ref(fact).map_or(0, |rel| rel.relid());
        let (root, clause) = (root.as_ptr().cast(), clause.as_ptr().cast());
        let sa = pg::clause_selectivity(root, clause, frelid.into(), 0, core::ptr::null_mut())?;
        return Ok((sa, keys));
    }
    let drows = sys_ref(dim).map_or(0.0, |rel| rel.rows());
    let mut keys = drows.max(1.0) * lookup_keys_guess_rs(root, fact, fatt, dim)?;
    let lim = subquery_limit(root, sys_ref(dim));
    if lim >= 0.0 {
        keys = keys.min(lim.max(1.0));
    }
    let sa = pg::variable_stats(root.as_ptr().cast(), fvar.as_ptr(), 0, 0.0)?;
    Ok(((keys / sa.distinct_count.max(1.0)).min(1.0), keys))
}
/// The restrictions that do not read the leading column.
fn off_key_quals(rel: RelOpt<'_>, lead: i16) -> Result<PgListRef<'_, Node>, SiftError> {
    let mut rest = PgListRef::NIL;
    let Some(rel) = rel else {
        return Ok(rest);
    };
    for restriction in rel.baserestrictinfo().of::<sys::RestrictInfo>() {
        let attrs = pg::ast_varattnos(restriction.clause().as_ptr().cast(), rel.relid().into())?;
        let leading = (lead as i32) - FIRST_LOW_INVALID_HEAP_ATT;
        if lead == 0 || !super::bms_is_member(leading, attrs.cast()) {
            rest = pg_lappend_ref(rest, Some(restriction.node()))?;
        }
    }
    Ok(rest)
}
pub(crate) fn off_key_sel_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    lead: i16,
    cap: f64,
) -> Result<f64, SiftError> {
    let target = sys_ref(rel);
    let rest = off_key_quals(target, lead)?;
    let Some(target) = target.filter(|_| !rest.is_empty()) else {
        return Ok(1.0f64.min(cap));
    };
    let (tuples, rows) = (target.tuples(), target.rows());
    let restrictions = target.baserestrictinfo();
    if target.statlist().is_empty() && tuples > 0.0 && rows > 1.0 {
        if rest.len() == restrictions.len() {
            return Ok((rows / tuples).min(cap));
        }
        if restrictions.len() - rest.len() == 1 {
            let lead_restriction = restrictions
                .of::<sys::RestrictInfo>()
                .find(|r| !super::list_member_ptr(rest.as_ptr().cast(), r.as_ptr().cast()));
            let lead_sel = lead_restriction
                .filter(|r| !r.pseudoconstant())
                .map(|r| r.norm_selec())
                .filter(|&sel| sel > 0.0 && sel <= 1.0);
            if let Some(lead_sel) = lead_sel {
                return Ok(((rows / tuples) / lead_sel).min(1.0).min(cap));
            }
        }
    }
    let (root, rest) = (root.as_ptr().cast(), rest.as_ptr().cast());
    let sa = pg::clauselist_selectivity(root, rest, target.relid().into(), 0, core::ptr::null_mut())?;
    Ok(sa.min(cap))
}
pub fn off_key_prune_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    ix: PlanIndexOpt<'_>,
    cap: f64,
) -> Result<(f64, f64), SiftError> {
    let lead = lead_heap_att_rs(ix)?;
    let target = sys_ref(rel);
    let rest = off_key_quals(target, lead)?;
    let relid = target.map_or(0, |rel| rel.relid());
    let (planner, quals) = (root.as_ptr().cast(), rest.as_ptr().cast());
    let sa = pg::clauselist_selectivity(planner, quals, relid.into(), 0, core::ptr::null_mut())?;
    let sel = sa.min(cap);
    let prune = index_prune_rs(root, rel, ix, rest)?.min(cap);
    Ok((prune, sel))
}
pub fn stat_int_span_rs(
    root: PlanRootOpt<'_>,
    v: NodeOpt<'_>,
    require_unique: bool,
) -> Result<Option<(i64, i64, f64, bool)>, SiftError> {
    let stats = pg::variable_range(crate::pg::opt_abi(root), v, u64::from(require_unique))?;
    if stats.found != 0 {
        Ok(Some((stats.lo, stats.hi, stats.distinct_count, stats.default_estimate != 0)))
    } else {
        Ok(None)
    }
}
pub(super) fn base_lead_att(relid: u32, table: bool, index: PlanIndexOpt<'_>) -> Result<i16, SiftError> {
    if table {
        Ok(backend::sift_range::index_paths::table_lead(u64::from(relid))? as i16)
    } else {
        lead_heap_att_rs(index)
    }
}
pub(super) fn stat_int_span(
    root: PlanRootOpt<'_>,
    var: NodeOpt<'_>,
    unique: bool,
) -> Result<(bool, i64, i64, f64, bool), SiftError> {
    if let Some((lo, hi, ndv, default)) = stat_int_span_rs(root, var, unique)? {
        return Ok((true, lo, hi, ndv, default));
    }
    let stats = pg::variable_stats(root.as_ptr().cast(), var.as_ptr(), 0, 0.0)?;
    Ok((false, i64::MAX, i64::MIN, stats.distinct_count, stats.default_estimate != 0))
}
