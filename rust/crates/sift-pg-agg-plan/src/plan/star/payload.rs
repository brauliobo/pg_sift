use crate::hooks::pg_fields;
use crate::pg::NodeOpt;
use crate::pg::planner_node;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, field_pointer, list_ptrs, read};
use crate::plan::host::fields::*;
use crate::plan::host::pg;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;

pub(crate) fn project_payload(
    p: &mut CAggPlan,
    d: usize,
    rel: NodeOpt<'_>,
    child: NodeOpt<'_>,
) -> Result<*mut PgNode, SiftError> {
    // SAFETY: a plan's `spec.ext` is null or the extension record it owns.
    let Some(x) = (unsafe { p.spec.ext.as_mut() }) else {
        return Ok(child.as_ptr());
    };
    if d >= x.ndims.max(0) as usize {
        return Ok(child.as_ptr());
    }
    let dim = &mut x.dim[d];
    let exprs = &p.dim_pexpr[d][..dim.npay.max(0) as usize];
    if exprs.iter().all(|e| e.is_null()) {
        return Ok(child.as_ptr());
    }
    let target = pg::copy_target(field_pointer(child.as_ptr(), FD_PATH_PATHTARGET))?;
    for (c, &expr) in exprs.iter().enumerate().filter(|(_, e)| !e.is_null()) {
        pg::add_column(target, pg::ast_copy(expr.cast())?, 0)?;
        dim.pres[c] = pg_fields::length(fd_ptr(target, FD_PATHTARGET_EXPRS).cast()) as i32;
    }
    pg::cost_target(p.root.cast(), target)?;
    let path = pg::project_path(p.root.cast(), rel.as_ptr(), child.as_ptr(), target)?;
    let parallel_safe = fd_get(child.as_ptr(), FD_PATH_PARALLEL_SAFE) != 0
        && pg::parallel_safe(p.root.cast(), field_pointer(target, FD_PATHTARGET_EXPRS))? != 0;
    fd_set(path, FD_PATH_PARALLEL_SAFE, u64::from(parallel_safe));
    Ok(path)
}

pub(crate) fn group_key_resno(root: NodeOpt<'_>, index: usize) -> Result<i32, SiftError> {
    let Some(clause) = list_ptrs(fd_ptr(root.as_ptr(), FD_PLANNERINFO_PROCESSED_GROUPCLAUSE)).nth(index) else {
        return Ok(0);
    };
    let parse = fd_ptr(root.as_ptr(), FD_PLANNERINFO_PARSE);
    let entry = pg::sort_tle(clause, read::query_target_list(planner_node(&parse)).cast())?;
    Ok(if entry.is_null() { 0 } else { read::tle_resno(planner_node(&entry)) as i32 })
}
