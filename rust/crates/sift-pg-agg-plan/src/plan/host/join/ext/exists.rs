use super::*;
use crate::plan::abi::join::CSiftAggJoinShape;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg::{Node, PlannerInfo, RestrictInfo};
pub fn exists_in_stmt(
    rel: PgRef<'_, Node>,
    out: Option<PgRef<'_, Node>>,
    extra: Option<PgRef<'_, Node>>,
) -> Result<bool, SiftError> {
    unsafe { sift_agg_exists_in_stmt(rel, out, extra) }
}
pub fn exists_join_clause(
    root: PgRef<'_, PlannerInfo>,
    sh: &CSiftAggJoinShape,
    ri: PgRef<'_, RestrictInfo>,
) -> Result<bool, SiftError> {
    unsafe { sift_agg_exists_join_clause(root, sh, ri) }
}
pub fn exists_join(
    root: PgRef<'_, PlannerInfo>,
    sh: &mut CSiftAggJoinShape,
    ri: PgRef<'_, RestrictInfo>,
) -> Result<bool, SiftError> {
    sift_agg_exists_join(root, sh, ri)
}
pub(crate) use crate::ile::exists_plan::exists_plan as exists_subplan;
pub fn exists_exists_split<'a>(
    root: PgRef<'a, PlannerInfo>,
    sh: &mut CSiftAggJoinShape,
    ri: PgRef<'a, RestrictInfo>,
) -> Result<bool, SiftError> {
    unsafe { sift_agg_exists_split(root, sh, ri) }
}
