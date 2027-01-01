use crate::plan::host::join as host;
use sift_col_api::agg_join::{common::dim_hash_bytes_calc, host::star_chunks};
use sift_host::SiftError;
use sift_pg_base::pg::{borrow::PgRef, planner};
use sift_pg_sys::pg as sys;
type Root<'a> = PgRef<'a, sys::PlannerInfo>;
type Rel<'a> = PgRef<'a, sys::RelOptInfo>;

#[derive(Default)]
pub(crate) struct Dimension {
    pub readable: bool,
    pub limited: bool,
}
impl Dimension {
    fn base(&mut self, root: Root<'_>, rel: Rel<'_>) -> Result<bool, SiftError> {
        use sys::RTEKind as Kind;
        let kind = rel.rtekind();
        if !matches!(
            kind,
            Kind::RTE_RELATION | Kind::RTE_VALUES | Kind::RTE_CTE | Kind::RTE_SUBQUERY | Kind::RTE_FUNCTION
        ) || planner::is_volatile(rel.baserestrictinfo().node())?
            || planner::is_volatile(rel.reltarget().and_then(|target| target.exprs().node()))?
        {
            return Ok(false);
        }
        let source = match kind {
            Kind::RTE_FUNCTION => root.rte(rel.relid()).and_then(|r| r.functions().node()),
            Kind::RTE_VALUES => root.rte(rel.relid()).and_then(|r| r.values_lists().node()),
            Kind::RTE_SUBQUERY => rel.subroot().and_then(|sub| sub.parse()).map(|query| {
                self.limited |= query.limit_count().is_some() || query.limit_offset().is_some();
                query.node()
            }),
            _ => None,
        };
        Ok(source.is_none() || !planner::is_volatile(source)?)
    }
    pub fn inspect(root: Root<'_>, rel: Rel<'_>) -> Result<Self, SiftError> {
        let mut check = Self::default();
        if !rel.lateral_relids().is_empty() || rel.cheapest_total_path().is_none_or(|p| p.param_info().is_some()) {
            return Ok(check);
        }
        check.readable = match rel.reloptkind() {
            sys::RelOptKind::RELOPT_BASEREL => check.base(root, rel)?,
            sys::RelOptKind::RELOPT_JOINREL => {
                for child in rel.relids().iter().filter_map(|id| root.rel(id)) {
                    if !check.base(root, child)? {
                        return Ok(check);
                    }
                }
                true
            }
            _ => false,
        };
        Ok(check)
    }
    pub fn fits(&self, rel: Rel<'_>, count: i32) -> Result<bool, SiftError> {
        let width = rel.reltarget().map_or(0, |t| t.width());
        let bytes = dim_hash_bytes_calc(rel.rows(), width) * if self.limited { 2.0 } else { 1.0 };
        Ok(self.readable && bytes <= host::ext::budgets(count as u64)?[2] as f64)
    }
    pub fn passes(&self, rel: Rel<'_>, count: i32, mode: u32, pairs: bool) -> Result<bool, SiftError> {
        Ok(self.fits(rel, count)? || (self.readable && !self.limited && star_chunks(mode, pairs)))
    }
}
pub(crate) fn join_dim_rel_ok(root: Root<'_>, rel: Rel<'_>, count: i32) -> Result<bool, SiftError> {
    Dimension::inspect(root, rel)?.fits(rel, count)
}
