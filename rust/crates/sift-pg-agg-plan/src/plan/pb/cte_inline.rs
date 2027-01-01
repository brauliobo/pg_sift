use super::backend;
use super::backend::query;
use super::refuse::agg_refuse_rs;
use crate::plan::consts::{AGG_REFUSE_JOIN, CTE_MAX_COPIES, CTE_MAX_NESTED_COPIES};
use crate::plan::cte::trial::sift_rs_cte_copy_cap;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as sys;

fn plain_agg_cte_body(body: Option<PgRef<'_, sys::Query>>) -> bool {
    let Some(body) = body else {
        return false;
    };
    if body.command_type() != sys::CmdType::CMD_SELECT
        || body.set_operations().is_some()
        || !body.row_marks().is_empty()
    {
        return false;
    }
    body.has_aggs() || !body.group_clause().is_empty() || !body.grouping_sets().is_empty()
}
pub fn cte_inline_ctes_impl(
    q: Option<PgRef<'_, PgNode>>,
    w: Option<PgRef<'_, PgNode>>,
    scope_only: bool,
    mark_dimensions: bool,
) -> Result<(), SiftError> {
    let with_qs = backend::cte_gsets::init_walk(q, w, scope_only)?;
    let gf = query::guc_flags();
    let scope_en = (gf.flags & (1 << 3)) != 0;
    if !scope_only && scope_en {
        'outer: for wi in with_qs.of::<sys::Query>() {
            // SAFETY: `wi` is a live `Query`.
            let wi_node = unsafe { PgRef::from_raw(wi.as_ptr().cast()) };
            for item in wi.cte_list().iter().flatten() {
                // SAFETY: `item` is a live `CommonTableExpr`.
                let item_node = unsafe { PgRef::from_raw(item.as_ptr().cast()) };
                if backend::cte_gsets::cte_dependencies::prepare_proof(wi_node, item_node, w, mark_dimensions)?
                    && !mark_dimensions
                {
                    break 'outer;
                }
            }
        }
    }
    backend::cte_gsets::cte_dependencies::end_proof(q, w, scope_only)
}
pub fn mark_cte_impl(
    q: Option<PgRef<'_, PgNode>>,
    cte: Option<PgRef<'_, PgNode>>,
    read: Option<PgRef<'_, PgNode>>,
    w: Option<PgRef<'_, PgNode>>,
) -> Result<(), SiftError> {
    let Some(info) = backend::cte_gsets::read_cte(cte, read, w)? else {
        return Ok(());
    };
    let max_copies = sift_rs_cte_copy_cap(info.copies, &info.bc, &info.be, CTE_MAX_COPIES, CTE_MAX_NESTED_COPIES);
    let pagg = plain_agg_cte_body(info.body);
    let gf = query::guc_flags();
    let explain_ref = (gf.flags & (1 << 8)) != 0;
    if backend::cte_gsets::inline_cte(q, cte, read, w, max_copies as i64, pagg, explain_ref)? {
        agg_refuse_rs(
            "single",
            AGG_REFUSE_JOIN,
            Some("multi-referenced CTE could not be inlined safely for aggregate pushdown"),
            0.0,
            -1.0,
        )?;
    }
    Ok(())
}
