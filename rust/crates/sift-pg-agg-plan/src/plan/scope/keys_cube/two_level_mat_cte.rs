use super::keys::any_sublink_lhs;
use super::two_level::{AP_RTE_CTE, AP_RTE_RELATION, query_plain_select_shape};
use crate::pg::opt_abi;
use crate::plan::abi::scope::{CSiftScopeLeg, ScopePlan};
use crate::plan::scope::match_driver::{bind_leg, open_legs, single_pairs};
use crate::plan::scope::matching::Query;
use crate::plan::scope::matching::pairs::{cte_query, joined_by_member};
use crate::plan::scope::periods::cover::table_col_is_unique;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::raw;
use crate::plan::scope::plan_path::fact_attno;
use crate::plan::scope::union::find_union_scope;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::exprs;
use sift_pg_sys::pg as sys;
use sift_scope_plan::union_probe::UnionProbeMemoEntry;

type Expr<'p> = PgRef<'p, sys::Node>;

fn flatten_and_quals<'p>(q: Expr<'p>, out: &mut Vec<Expr<'p>>) {
    if let Some(children) = q.list().or_else(|| exprs::and_args(q)) {
        for child in children.iter().flatten() {
            flatten_and_quals(child, out);
        }
    } else {
        out.push(q);
    }
}

fn plain_single_rel_select(q: Query<'_>) -> Result<Option<(i32, u32, Option<Expr<'_>>)>, SiftError> {
    let raw = q.as_ptr().cast();
    if nodes::query_reads_rls(raw)? != 0 || nodes::volatile(raw)? != 0 || !query_plain_select_shape(raw, false)? {
        return Ok(None);
    }
    let Some(from) = q.jointree() else { return Ok(None) };
    let items = from.fromlist();
    if items.len() != 1 {
        return Ok(None);
    }
    let Some(reference) = items.get(0).and_then(PgRef::cast::<sys::RangeTblRef>) else { return Ok(None) };
    let rti = reference.rtindex();
    let Some(rte) = crate::plan::scope::matching::range_entry_at(q, rti) else {
        return Ok(None);
    };
    let flags = scope_pg::range_entry(rte.as_ptr().cast())?.0;
    if (flags & 0xF) != AP_RTE_RELATION || (flags & (16 | 32 | 64 | 256)) != 0 {
        return Ok(None);
    }
    Ok(Some((rti, rte.relid(), from.quals())))
}

fn member_var(expr: Expr<'_>, rel: i32) -> Option<PgRef<'_, sys::Var>> {
    exprs::unrelabeled(expr)?
        .cast::<sys::Var>()
        .filter(|v| v.varno() as i32 == rel && v.varlevelsup() == 0 && v.varattno() > 0)
}

pub(super) fn match_single_leg_subquery(sub: Query<'_>, leg: CSiftScopeLeg) -> Result<bool, SiftError> {
    let Some((rti, oid, _)) = plain_single_rel_select(sub)? else { return Ok(false) };
    let targets = sub.target_list();
    Ok(oid == leg.rel
        && targets.len() == 1
        && targets
            .get(0)
            .and_then(PgRef::cast::<sys::TargetEntry>)
            .filter(|e| !e.resjunk())
            .and_then(|e| e.expr())
            .and_then(|e| member_var(e, rti))
            .is_some_and(|v| v.varattno() == leg.member))
}

/// Extract `(cand_d_att, member_id_type, sublinks)` from a `MATERIALIZED` member CTE.
/// When `allow_extra_quals` is false (two-scope cover mode), every qual must be an
/// `IN` sublink or `IS NOT NULL` on the unique member column. When true (per-member
/// list-cube mode), extra member-table filters are permitted.
pub(super) fn extract_mat_cte_sublinks_ex<'p>(
    root: PgRef<'p, sys::PlannerInfo>,
    p_rti: i32,
    allow_extra_quals: bool,
) -> Result<Option<(i16, u32, Vec<Query<'p>>)>, SiftError> {
    let p_rte = opt_abi(root.rte(p_rti as u32)).as_ptr();
    let r0 = scope_pg::range_entry(p_rte)?;
    if (r0.0 & 0xF) != AP_RTE_CTE || (r0.0 & (16 | 32 | 64 | 256)) != 0 {
        return Ok(None);
    }
    let cte = cte_query(root.as_ptr().cast(), p_rte)?;
    let Some(cte_q) = (unsafe { PgRef::<sys::Query>::from_raw(cte.cast()) }) else { return Ok(None) };
    let Some((dim_rti, dim_oid, raw_quals)) = plain_single_rel_select(cte_q)? else {
        return Ok(None);
    };
    let mut quals = Vec::new();
    if let Some(q) = raw_quals {
        flatten_and_quals(q, &mut quals);
    }
    let mut cand_att = 0i16;
    let mut sublinks: Vec<Query<'p>> = Vec::new();
    let mut other_nn_atts: Vec<i16> = Vec::new();
    for &q in &quals {
        if let Some(link) = q.cast::<sys::SubLink>() {
            let Some(var) = any_sublink_lhs(link)?.and_then(|e| member_var(e, dim_rti)) else {
                if !allow_extra_quals {
                    return Ok(None);
                }
                continue;
            };
            let att = var.varattno();
            let Some(select) = link.subselect().and_then(PgRef::cast::<sys::Query>) else { return Ok(None) };
            if cand_att == 0 {
                cand_att = att;
            }
            if att == cand_att {
                sublinks.push(select);
            } else if !allow_extra_quals {
                return Ok(None);
            }
        } else if !allow_extra_quals {
            let Some(var) = q
                .cast::<sys::NullTest>()
                .filter(|t| t.nulltesttype() == sys::NullTestType::IS_NOT_NULL && !t.argisrow())
                .and_then(|t| t.arg())
                .and_then(|e| member_var(e, dim_rti))
            else {
                return Ok(None);
            };
            other_nn_atts.push(var.varattno());
        }
    }
    if cand_att <= 0
        || sublinks.is_empty()
        || (!allow_extra_quals && other_nn_atts.iter().any(|&a| a != cand_att))
        || !table_col_is_unique(dim_oid, cand_att)?
    {
        return Ok(None);
    }
    for (i, entry) in cte_q.target_list().iter().enumerate() {
        if let Some(var) = entry
            .and_then(PgRef::cast::<sys::TargetEntry>)
            .filter(|e| !e.resjunk())
            .and_then(|e| e.expr())
            .and_then(|e| member_var(e, dim_rti))
            .filter(|v| v.varattno() == cand_att)
        {
            let mty = var.vartype();
            return Ok((mty != 0).then_some(((i + 1) as i16, mty, sublinks)));
        }
    }
    Ok(None)
}

/// Match a `MATERIALIZED` member CTE whose `WHERE` clause intersects two scope
/// `IN` sublinks (one matching `cand`'s single-leg scope `ord` and the other
/// matching a sibling scope cover probe via `find_union_scope`).
pub(super) fn try_match_twoscope_mat_cte(pl: &mut ScopePlan<'_>, ord: i32) -> Result<bool, SiftError> {
    if pl.pairs.is_none() {
        return Ok(false);
    }
    let p_rti = scope_pg::relation_base(raw(pl.pairs))?.0 as i32;
    let Some((cand_d_att, _, sublinks)) = extract_mat_cte_sublinks_ex(pl.root, p_rti, false)? else {
        return Ok(false);
    };
    if sublinks.len() != 2 {
        return Ok(false);
    }
    let (legs, nlegs) = open_legs(pl, ord)?;
    if nlegs != 1 || !single_pairs(pl, ord)? {
        return Ok(false);
    }
    let mut matched: Option<(Query<'_>, UnionProbeMemoEntry)> = None;
    for idx in 0..2 {
        let primary_sub = sublinks[idx];
        let cover_sub = sublinks[1 - idx];
        if !match_single_leg_subquery(primary_sub, legs[0])? {
            continue;
        }
        if let Some(cover) = find_union_scope(cover_sub)? {
            matched = Some((primary_sub, cover));
            break;
        }
    }
    let Some((primary_sub, cover)) = matched else {
        return Ok(false);
    };
    if !bind_leg(pl, &legs[0], ord)? {
        return Ok(false);
    }
    pl.pairs_query = Some(primary_sub);
    pl.pairs_member_att = cand_d_att;
    pl.once = true;
    pl.spec.has_cover_probe = true;
    pl.spec.has_member_subset = true;
    pl.spec.cover_scope_ix = cover.scope_ix;
    pl.spec.cover_scope_ord = cover.scope_ord;
    pl.spec.cover_key = cover.target_key;
    let fk = fact_attno(pl, pl.layout.member_col)?;
    if !joined_by_member(pl, fk)? {
        return Ok(false);
    }
    Ok(true)
}
