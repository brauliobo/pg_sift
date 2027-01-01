use super::*;
use crate::plan::abi::join::CSiftAggJoinShape;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg::{Node, PlannerInfo, RestrictInfo};
pub fn exists_in_stmt(
    rel: PgRef<'_, Node>,
    out: Option<PgRef<'_, Node>>,
    extra: Option<PgRef<'_, Node>>,
) -> Result<bool, SiftError> {
    unsafe {
        sift_agg_exists_in_stmt(
            rel.as_ptr().cast(),
            out.map_or(ptr::null(), |p| p.as_ptr().cast()),
            extra.map_or(ptr::null(), |p| p.as_ptr().cast()),
        )
    }
}
pub fn exists_join_clause(
    root: PgRef<'_, PlannerInfo>,
    sh: &CSiftAggJoinShape,
    ri: PgRef<'_, RestrictInfo>,
) -> Result<bool, SiftError> {
    unsafe { sift_agg_exists_join_clause(root.as_ptr().cast(), sh, ri.as_ptr().cast()) }
}
pub fn exists_join(
    root: PgRef<'_, PlannerInfo>,
    sh: &mut CSiftAggJoinShape,
    ri: PgRef<'_, RestrictInfo>,
) -> Result<bool, SiftError> {
    unsafe { sift_agg_exists_join(root.as_ptr().cast(), sh, ri.as_ptr().cast()) }
}
pub fn exists_subplan(a: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(crate::ile::exists_plan::exists_subplan_impl(crate::pg::u64_const::<sift_abi::PgNode>(a))?.cast_mut())
}
pub fn exists_exists_split(
    root: PgRef<'_, PlannerInfo>,
    sh: &mut CSiftAggJoinShape,
    ri: PgRef<'_, RestrictInfo>,
) -> Result<bool, SiftError> {
    unsafe { sift_agg_exists_split(root.as_ptr().cast(), sh, ri.as_ptr().cast()) }
}
