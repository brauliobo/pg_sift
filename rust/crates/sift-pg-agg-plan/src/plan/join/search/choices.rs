use super::errors::has_custom_path;
use crate::plan::host::pg::RelationPaths;
use crate::plan::host::{join, pg};
use crate::plan::join::pg::pg_cost_gucs;
use sift_cost::dim_guard::{guard_effective_fraction, guard_keep_sorted};
use sift_host::SiftError;
use sift_pg_base::pg::{
    borrow::{PgListRef, PgRef},
    exprs, planner,
};
use sift_pg_sys::pg as sys;
type Path<'a> = PgRef<'a, sys::Path>;
type Root<'a> = PgRef<'a, sys::PlannerInfo>;
#[derive(Copy, Clone, PartialEq)]
pub(crate) enum Purpose {
    Reads,
    Guard,
}
pub(crate) fn paths<'a>(
    root: Root<'a>,
    out: &'a RelationPaths<'_>,
    purpose: Purpose,
) -> Result<Vec<Path<'a>>, SiftError> {
    let fraction = root.tuple_fraction();
    let limited = fraction > 0.0 || root.parse().is_some_and(|q| q.limit_count().is_some());
    let mut candidates = Vec::new();
    for path in out.paths().of::<sys::Path>() {
        if !has_custom_path(Some(path), purpose == Purpose::Reads)? {
            candidates.push(path);
        }
    }
    let Some(&first) = candidates.first() else { return Ok(candidates) };
    let mut total = first;
    for &path in &candidates[1..] {
        if planner::costs_less(path, total)? {
            total = path
        }
    }
    let mut result = vec![total];
    if limited {
        let mut startup = first;
        let mut partial = first;
        let share = guard_effective_fraction(fraction, total.rows());
        for &path in &candidates[1..] {
            if pg::compare_startup(path.as_ptr().cast(), startup.as_ptr().cast(), 0, 0.0)? < 0 {
                startup = path
            }
            if pg::compare_startup(path.as_ptr().cast(), partial.as_ptr().cast(), 1, share)? < 0 {
                partial = path
            }
        }
        result.extend([startup, partial]);
    }
    let mut sort_cost = None;
    for path in candidates.into_iter().filter(|p| !p.pathkeys().is_empty()) {
        if !limited && purpose == Purpose::Guard && pg_cost_gucs()?.enable_sort {
            let cost = match sort_cost {
                Some(cost) => cost,
                None => *sort_cost.insert(join::complex::tail::target_sort_cost(root, total)?),
            };
            let disabled = pg::compare_disabled(crate::pg::opt_abi(Some(path)), crate::pg::opt_abi(Some(total)))?;
            if !guard_keep_sorted(disabled.more != 0, disabled.less != 0, path.total_cost(), cost) {
                continue;
            }
        }
        result.push(path);
    }
    Ok(result)
}
pub(crate) fn list<'a>(
    root: Root<'a>,
    out: &'a RelationPaths<'_>,
    purpose: Purpose,
) -> Result<PgListRef<'a, sys::Node>, SiftError> {
    let nodes: Vec<_> = paths(root, out, purpose)?.into_iter().map(|path| path.node()).collect();
    exprs::list_of(&nodes)
}
