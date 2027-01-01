use super::backend::query;
pub use super::rollup_markers::scope_shape_why_rs;
use super::{backend, pg_expr_walk};
use crate::pg::NodeOpt;
use crate::plan::consts::{F_AVG_FLOAT4_WORD as F_AVG_FLOAT4, F_AVG_FLOAT8_WORD as F_AVG_FLOAT8};
use crate::plan::consts::{F_SUM_FLOAT4, F_SUM_FLOAT8};
use crate::plan::cte::decisions::sift_rs_f6_marker_join_reason;
use crate::plan::host::pg;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::exprs;
use sift_pg_sys::pg as sys;

fn scope_float_nan_walk(
    node: Option<PgRef<'_, sys::Node>>,
    root: PgRef<'_, sys::PlannerInfo>,
    found: &mut bool,
) -> Result<bool, SiftError> {
    let Some(node) = node else {
        return Ok(*found);
    };
    if *found {
        return Ok(true);
    }
    if let Some(agg) = node.cast::<sys::Aggref>()
        && matches!(u64::from(agg.aggfnoid()), F_SUM_FLOAT4 | F_SUM_FLOAT8 | F_AVG_FLOAT4 | F_AVG_FLOAT8)
        && agg.args().len() == 1
        && let Some(var) = agg
            .args()
            .get(0)
            .and_then(PgRef::cast::<sys::TargetEntry>)
            .and_then(|tle| tle.expr())
            .and_then(exprs::unrelabeled)
            .and_then(PgRef::cast::<sys::Var>)
        && var.varlevelsup() == 0
        && var.varno() > 0
        && var.varattno() > 0
        && let Some(rte) = root.rte(var.varno() as u32)
        && rte.rtekind() == sys::RTEKind::RTE_RELATION
    {
        let stats = pg::lookup_column_stats(u64::from(rte.relid()), var.varattno().into(), var.vartype().into())?;
        if stats.found != 0 && stats.nan != 0 {
            *found = true;
            return Ok(true);
        }
    }
    pg_expr_walk(Some(node), &mut |child| scope_float_nan_walk(child, root, found))
}
pub(super) fn scope_out_float_sum_has_nan_rs(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    out: Option<PgRef<'_, sys::RelOptInfo>>,
) -> Result<bool, SiftError> {
    let (Some(root), Some(out)) = (root, out) else {
        return Ok(false);
    };
    let Some(target) = out.reltarget() else {
        return Ok(false);
    };
    let mut found = false;
    let _ = scope_float_nan_walk(target.exprs().node(), root, &mut found)?;
    Ok(found)
}
pub(crate) fn marker_joins_rs(p: NodeOpt<'_>) -> Result<(), SiftError> {
    let gf = query::guc_flags();
    let scope_en = (gf.flags & (1 << 3)) != 0;
    let api = query::node_fields::aggplan_info(p);
    // SAFETY: `api.rel` is null or a live `RelOptInfo`, and its join clauses are live nodes.
    unsafe {
        let Some(rel) = PgRef::<sys::RelOptInfo>::from_raw(api.rel.cast()) else {
            return Ok(());
        };
        for ri in rel.joininfo().of::<sys::RestrictInfo>() {
            let clause = ri.clause().and_then(|c| PgRef::from_raw(c.as_ptr().cast()));
            if backend::win_scope::scope_summary::marker_flags(clause)?.0 {
                let why = sift_rs_f6_marker_join_reason(scope_en, ri.is_pushed_down());
                backend::win_scope::scope_summary::marker_note(p, Some(why))?;
            }
        }
    }
    Ok(())
}
