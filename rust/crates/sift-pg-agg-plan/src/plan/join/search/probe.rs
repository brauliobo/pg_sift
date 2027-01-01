use super::{choices, errors, reads::ids};
use crate::ile::safety;
use crate::plan::host::pg::RelationPaths;
use crate::plan::host::{inlines, join};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_sys::pg as sys;
use sift_planner::join::{
    empty_reads::{
        ClassifyProbeKeyFirstJoinArgs, PKF_ACCEPT, PKF_RECURSE_INNER, PKF_RECURSE_OUTER, classify_probe_key_first_join,
    },
    order_plan::{JOIN_KIND_HASH, JOIN_KIND_MERGE, JOIN_KIND_NEST},
};

type Root<'a> = PgRef<'a, sys::PlannerInfo>;
type Path<'a> = PgRef<'a, sys::Path>;
type Found = Result<bool, SiftError>;

fn raising_op(root: Root<'_>, clauses: PgListRef<'_, sys::Node>) -> Found {
    let Some(clause) = clauses.get(0).and_then(PgRef::cast::<sys::RestrictInfo>).and_then(|ri| ri.clause()) else {
        return Ok(false);
    };
    Ok(clause.tag() == sys::NodeTag::T_OpExpr && safety::planned_expression_raises(root, Some(clause))?)
}
fn nest(root: Root<'_>, jp: PgRef<'_, sys::JoinPath>, mut inner: Path<'_>, fact: u32) -> Found {
    if let Some(memo) = inner.cast::<sys::MemoizePath>()
        && safety::planned_expression_raises(root, memo.param_exprs().get(0))?
    {
        let Some(path) = memo.subpath() else { return Ok(false) };
        inner = path;
    }
    if inner.param_info().is_some() {
        let Some(ri) = inner
            .cast::<sys::IndexPath>()
            .and_then(|ix| ix.indexclauses().get(0))
            .and_then(|cl| crate::plan::pb::backend::query::node_fields::restriction(Some(cl)))
        else {
            return Ok(false);
        };
        let Some(clause) = ri.clause() else { return Ok(false) };
        return Ok(clause.tag() == sys::NodeTag::T_OpExpr
            && ri.clause_relids().contains(fact)
            && safety::planned_expr_may_raise_after_impl(
                root.as_ptr().cast(),
                clause.as_ptr().cast(),
                core::ptr::null_mut(),
            )?);
    }
    let scan = inner.cast::<sys::MaterialPath>().and_then(|m| m.subpath()).unwrap_or(inner);
    let clauses = jp.joinrestrictinfo();
    Ok(clauses.len() == 1 && join::complex::jpg_path_tag_and_sub(scan.as_ptr().cast()).2 && raising_op(root, clauses)?)
}
fn first(root: Root<'_>, p: Path<'_>, fact: u32, dim: PgSet<'_>) -> Found {
    if p.param_info().is_some() {
        return Ok(false);
    }
    if let Some(sub) = p.whole_input() {
        return first(root, sub, fact, dim);
    }
    if let Some(children) = errors::append_children(p) {
        for child in children.of::<sys::Path>() {
            if !first(root, child, fact, dim)? {
                return Ok(false);
            }
        }
        return Ok(!children.is_empty());
    }
    let Some(jp) = p.cast::<sys::JoinPath>() else { return Ok(false) };
    let (Some(outer), Some(inner)) = (jp.outerjoinpath(), jp.innerjoinpath()) else { return Ok(false) };
    let (left, right) = (ids(outer), ids(inner));
    let fo = left.contains(fact) && right.iter().eq(dim.iter());
    let fi = right.contains(fact) && left.iter().eq(dim.iter());
    let (kind, hash_first, sort_outer, sort_inner, raises) = if let Some(hash) = p.cast::<sys::HashPath>() {
        (
            JOIN_KIND_HASH,
            inlines::sift_agg_join_hash_outer_first(hash.as_ptr().cast()),
            false,
            false,
            raising_op(root, hash.path_hashclauses())?,
        )
    } else if let Some(merge) = p.cast::<sys::MergePath>() {
        (
            JOIN_KIND_MERGE,
            false,
            inlines::sift_agg_join_merge_sorts_outer(merge.as_ptr().cast())?,
            !merge.innersortkeys().is_empty(),
            raising_op(root, merge.path_mergeclauses())?,
        )
    } else {
        (JOIN_KIND_NEST, false, false, false, false)
    };
    let action = classify_probe_key_first_join(ClassifyProbeKeyFirstJoinArgs {
        join_kind: kind,
        fact_outer: fo,
        fact_inner: fi,
        fside_singleton: if fo { left } else { right }.iter().count() == 1,
        outer_param_null: outer.param_info().is_none(),
        inner_param_null: inner.param_info().is_none(),
        hash_outer_first: hash_first,
        merge_sorts_outer: sort_outer,
        merge_has_innersort: sort_inner,
        first_clause_raising_op: raises,
        nest_inner_raising_probe: kind == JOIN_KIND_NEST
            && fo
            && outer.param_info().is_none()
            && nest(root, jp, inner, fact)?,
        outer_has_fact_and_dim: left.contains(fact) && dim.is_subset(left),
        inner_overlaps_dim: right.overlaps(dim),
        inner_has_fact_and_dim: right.contains(fact) && dim.is_subset(right),
        outer_overlaps_dim: left.overlaps(dim),
    });
    match action {
        PKF_ACCEPT => Ok(true),
        PKF_RECURSE_OUTER => first(root, outer, fact, dim),
        PKF_RECURSE_INNER => first(root, inner, fact, dim),
        _ => Ok(false),
    }
}
pub(super) fn key_first(root: Root<'_>, out: PgRef<'_, sys::RelOptInfo>, fact: u32, dim: PgSet<'_>) -> Found {
    let lists = RelationPaths::new(out);
    let paths = choices::paths(root, &lists, choices::Purpose::Reads)?;
    if paths.is_empty() {
        return Ok(false);
    }
    let accepts = |p| Ok::<_, SiftError>(!errors::has_custom_path(Some(p), false)? && first(root, p, fact, dim)?);
    for p in paths {
        if !accepts(p)? {
            return Ok(false);
        }
    }
    if out.consider_parallel() {
        for p in lists.partial().of::<sys::Path>() {
            if !errors::has_custom_path(Some(p), true)? && !accepts(p)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
