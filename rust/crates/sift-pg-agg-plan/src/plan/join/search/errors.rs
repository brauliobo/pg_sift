use super::relations;
use crate::ile::safety;
use crate::plan::pb::join_star::join_dim_quals_raise_rs;
use sift_col_api::agg_join::rels::PathChecks;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_sys::pg as sys;
type Root<'a> = PgRef<'a, sys::PlannerInfo>;
type Path<'a> = PgRef<'a, sys::Path>;
type List<'a> = PgListRef<'a, sys::Node>;
type Checks<'a> = PathChecks<Path<'a>, Option<PgRef<'a, sys::PathTarget>>>;
type Found = Result<bool, SiftError>;

pub(crate) fn append_children(path: Path<'_>) -> Option<List<'_>> {
    if let Some(p) = path.cast::<sys::AppendPath>() {
        Some(p.subpaths())
    } else {
        Some(path.cast::<sys::MergeAppendPath>()?.subpaths())
    }
}
fn input(path: Path<'_>) -> Option<Path<'_>> {
    path.whole_input()
        .or_else(|| path.cast::<sys::LimitPath>()?.subpath())
        .or_else(|| path.cast::<sys::MemoizePath>()?.subpath())
}
fn clauses_raise(root: Root<'_>, clauses: List<'_>) -> Found {
    safety::planned_clauses_raise(root, clauses)
}
fn tree<'a>(root: Root<'_>, path: Option<Path<'a>>, checks: &mut Checks<'a>) -> Found {
    let Some(path) = path else { return Ok(false) };
    let target = path.pathtarget();
    if let Some(result) = checks.get(path, target) {
        return Ok(result);
    }
    let raises = check_path(root, path, checks)?;
    checks.record(path, target, raises);
    Ok(raises)
}
fn check_path<'a>(root: Root<'_>, path: Path<'a>, checks: &mut Checks<'a>) -> Found {
    if let Some(param) = path.param_info()
        && !param.ppi_clauses().is_empty()
        && clauses_raise(root, param.ppi_clauses())?
    {
        return Ok(true);
    }
    if let Some(target) = path.pathtarget()
        && !target.exprs().is_empty()
        && safety::planned_expression_raises(root, target.exprs().node())?
    {
        return Ok(true);
    }
    if let Some(join) = path.cast::<sys::JoinPath>() {
        return Ok(clauses_raise(root, join.joinrestrictinfo())?
            || tree(root, join.outerjoinpath(), checks)?
            || tree(root, join.innerjoinpath(), checks)?);
    }
    if let Some(children) = append_children(path) {
        for child in children.of::<sys::Path>() {
            if tree(root, Some(child), checks)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    tree(root, input(path), checks)
}
fn base(root: Root<'_>, path: Path<'_>, all_raise: bool) -> Found {
    let Some(parent) = path.parent() else { return Ok(false) };
    let ids = if matches!(parent.reloptkind().0, 2 | 3) { parent.top_parent_relids() } else { parent.relids() };
    if !all_raise && ids.is_subset(root.all_baserels()) {
        return Ok(false);
    }
    join_dim_quals_raise_rs(root, ids)
}
pub(crate) fn path_raises(root: Root<'_>, path: Option<Path<'_>>, clauses: List<'_>) -> Found {
    if clauses_raise(root, clauses)? {
        return Ok(true);
    }
    let Some(path) = path else { return Ok(false) };
    Ok(base(root, path, true)? || tree(root, Some(path), &mut Checks::default())?)
}
pub(super) fn search_paths_raise(
    root: Root<'_>,
    joined: PgSet<'_>,
    outer: Path<'_>,
    inner: Path<'_>,
    clauses: List<'_>,
) -> Found {
    let raises = relations::quals_raise(root)?;
    if raises && !root.all_baserels().is_subset(joined) {
        return Ok(true);
    }
    let mut checks = Checks::default();
    Ok(clauses_raise(root, clauses)?
        || base(root, outer, raises)?
        || tree(root, Some(outer), &mut checks)?
        || base(root, inner, raises)?
        || tree(root, Some(inner), &mut checks)?)
}

pub(crate) fn has_custom_path(path: Option<Path<'_>>, allow_sip: bool) -> Found {
    let Some(p) = path else { return Ok(false) };
    if p.cast::<sys::CustomPath>().is_some() {
        return Ok(!allow_sip || crate::plan::host::join::ext::tail::custom_path(p.node())?.0 & 8 == 0);
    }
    if let Some(children) = append_children(p) {
        for child in children.of::<sys::Path>() {
            if has_custom_path(Some(child), allow_sip)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let children = if let Some(join) = p.cast::<sys::JoinPath>() {
        [join.outerjoinpath(), join.innerjoinpath()]
    } else if let Some(set) = p.cast::<sys::SetOpPath>() {
        set.inputs()
    } else if let Some(union) = p.cast::<sys::RecursiveUnionPath>() {
        [union.leftpath(), union.rightpath()]
    } else {
        let child = input(p)
            .or_else(|| p.cast::<sys::LockRowsPath>()?.subpath())
            .or_else(|| p.cast::<sys::ModifyTablePath>()?.subpath());
        return has_custom_path(child, allow_sip);
    };
    Ok(has_custom_path(children[0], allow_sip)? || has_custom_path(children[1], allow_sip)?)
}
fn query(root: Root<'_>) -> Result<PgRef<'_, sys::Query>, SiftError> {
    root.parse().ok_or_else(|| SiftError::invariant("planner root has a query"))
}
pub(super) fn need_block(root: Root<'_>) -> Found {
    let q = query(root)?;
    Ok(sift_planner::join::pair_period::pair_need_block(
        q.limit_count().is_some(),
        root.tuple_fraction(),
        q.has_window_funcs(),
        q.has_target_srfs(),
        safety::sorts_raise(q)?,
        safety::planned_expression_raises(root, q.having_qual())?,
        safety::planned_expression_raises(root, q.target_list().node())?,
    ))
}
fn target_raises(root: Root<'_>, path: Option<Path<'_>>) -> Found {
    let Some(exprs) = path.and_then(|p| p.pathtarget()).and_then(|target| target.exprs().node()) else {
        return Ok(false);
    };
    safety::planned_expression_raises(root, Some(exprs))
}
pub(crate) fn whole_input_block(root: Root<'_>, p: Path<'_>, need: bool) -> Found {
    if let Some(agg) = p.cast::<sys::AggPath>() {
        let q = query(root)?;
        return Ok(safety::query_aggregates_raise(q)?
            || safety::sort_raises(q.group_clause(), q.target_list())?
            || target_raises(root, agg.subpath())?
            || (need && !matches!(agg.aggstrategy().0, 0 | 2)));
    }
    if p.cast::<sys::SortPath>().is_some() || p.cast::<sys::UniquePath>().is_some_and(|u| u.uses_sort()) {
        return Ok(safety::sorts_raise(query(root)?)? || target_raises(root, p.whole_input())?);
    }
    Ok(need || (p.cast::<sys::ProjectionPath>().is_some() && target_raises(root, Some(p))?))
}
pub(crate) fn subquery_blocking(root: Root<'_>, p: Path<'_>) -> Found {
    let Some(scan) = p.cast::<sys::SubqueryScanPath>() else { return Ok(false) };
    let Some(parent) = p.parent() else { return Ok(false) };
    let Some(subroot) = parent.subroot() else { return Ok(false) };
    if clauses_raise(root, parent.baserestrictinfo())? || target_raises(root, Some(p))? {
        return Ok(false);
    }
    let mut sub = scan.subpath();
    while let Some(proj) = sub.and_then(|path| path.cast::<sys::ProjectionPath>()) {
        if target_raises(subroot, sub)? {
            return Ok(false);
        }
        sub = proj.subpath();
    }
    if let Some(limit) = sub.and_then(|path| path.cast::<sys::LimitPath>()) {
        if safety::planned_expression_raises(subroot, limit.limit_offset())?
            || safety::planned_expression_raises(subroot, limit.limit_count())?
        {
            return Ok(false);
        }
        sub = limit.subpath();
    }
    let Some(path) = sub else { return Ok(false) };
    Ok(path.cast::<sys::SortPath>().is_some()
        || (path.cast::<sys::CustomPath>().is_some()
            && crate::plan::host::join::ext::tail::custom_path(path.node())?.0 & 17 != 0))
}
