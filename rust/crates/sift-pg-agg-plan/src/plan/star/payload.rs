use crate::pg::NodeOpt;
use crate::pg::planner_node;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::host::client::{list_ptrs, read};

use crate::plan::host::pg;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;

pub(crate) fn project_payload<'pg>(
    p: &mut CAggPlan,
    d: usize,
    rel: NodeOpt<'_>,
    child: NodeOpt<'pg>,
) -> Result<NodeOpt<'pg>, SiftError> {
    // SAFETY: a plan's `spec.ext` is null or the extension record it owns.
    let Some(x) = (unsafe { p.spec.ext.as_mut() }) else {
        return Ok(child);
    };
    if d >= x.ndims.max(0) as usize {
        return Ok(child);
    }
    let dim = &mut x.dim[d];
    let exprs = &p.dim_pexpr[d][..dim.npay.max(0) as usize];
    if exprs.iter().all(|e| e.is_null()) {
        return Ok(child);
    }
    let target = pg::copy_target(child!(child, Path, pathtarget).as_ptr())?;
    for (c, &expr) in exprs.iter().enumerate().filter(|(_, e)| !e.is_null()) {
        pg::add_column(target, pg::ast_copy(expr.cast())?, 0)?;
        dim.pres[c] = crate::pg::planner_list(&child!(&target, PathTarget, exprs).as_ptr().cast()).len() as i32;
    }
    pg::cost_target(p.root.cast(), target)?;
    let path = pg::project_path(p.root.cast(), rel.as_ptr(), child.as_ptr(), target)?;
    let parallel_safe = field!(child, Path, parallel_safe)
        && pg::parallel_safe(p.root.cast(), child!(&target, PathTarget, exprs).as_ptr())? != 0;
    set_fields!(path, Path, parallel_safe = parallel_safe);
    Ok(unsafe { crate::pg::borrow_node(path) })
}

pub(crate) fn group_key_resno(root: NodeOpt<'_>, index: usize) -> Result<i32, SiftError> {
    let Some(clause) = list_ptrs(child!(root, PlannerInfo, processed_group_clause).as_ptr()).nth(index) else {
        return Ok(0);
    };
    let parse = child!(root, PlannerInfo, parse).as_ptr();
    let entry = pg::sort_tle(clause, read::query_target_list(planner_node(&parse)).cast())?;
    Ok(if entry.is_null() { 0 } else { read::tle_resno(planner_node(&entry)) as i32 })
}
use crate::plan::fields::child;
use crate::plan::fields::field;
use crate::plan::fields::set_fields;
