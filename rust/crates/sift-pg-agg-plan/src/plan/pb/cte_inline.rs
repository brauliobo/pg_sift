use super::backend;
use super::backend::query;
use super::refuse::agg_refuse_rs;
use crate::plan::consts::{AGG_REFUSE_JOIN, CMD_SELECT, CTE_MAX_COPIES, CTE_MAX_NESTED_COPIES};
use crate::plan::cte::trial::sift_rs_cte_copy_cap;
use crate::plan::pb::leaf::pb_slice_ro;
use sift_host::SiftError;
fn plain_agg_cte_body(body: *const sift_abi::handles::Query) -> bool {
    let qi = query::query_info(body.cast_mut().cast());
    let ql = query::query_lists(body.cast_mut().cast());
    if qi.command != CMD_SELECT
        || !ql.set_operations.is_null()
        || backend::cte_gsets::cte_dependencies::has_row_marks(body)
    {
        return false;
    }
    (qi.flags & 1) != 0 || !ql.groups.is_null() || !ql.grouping_sets.is_null()
}
pub fn cte_inline_ctes_impl(
    q: *mut sift_abi::PgNode,
    w: *mut sift_abi::PgNode,
    scope_only: bool,
    mark_dimensions: bool,
) -> Result<(), SiftError> {
    let with_qs = backend::cte_gsets::init_walk(q, w, scope_only)?;
    let gf = query::guc_flags();
    let scope_en = (gf.flags & (1 << 3)) != 0;
    if !scope_only && scope_en {
        'outer: for wi in
            unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(with_qs.cast()) }
        {
            let ql = query::query_lists(wi.cast());
            for item in
                unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(ql.ctes.cast()) }
            {
                if backend::cte_gsets::cte_dependencies::prepare_proof(
                    wi,
                    item.cast(),
                    w,
                    mark_dimensions,
                )? && !mark_dimensions
                {
                    break 'outer;
                }
            }
        }
    }
    backend::cte_gsets::cte_dependencies::end_proof(q, w, scope_only)
}
pub fn mark_cte_impl(
    q: *mut sift_abi::PgNode,
    cte: *mut sift_abi::PgNode,
    read: *mut sift_abi::PgNode,
    w: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    unsafe {
        let Some(info) = backend::cte_gsets::read_cte(cte.cast(), read, w)? else {
            return Ok(());
        };
        let bc = pb_slice_ro::<i32>(info.bc.cast(), info.count);
        let be = pb_slice_ro::<i32>(info.be.cast(), info.count);
        let max_copies = sift_rs_cte_copy_cap(
            info.copies,
            bc.as_ptr(),
            be.as_ptr(),
            info.count as u32,
            CTE_MAX_COPIES,
            CTE_MAX_NESTED_COPIES,
        );
        let pagg = plain_agg_cte_body(info.body.cast());
        let gf = query::guc_flags();
        let explain_ref = (gf.flags & (1 << 8)) != 0;
        if backend::cte_gsets::inline_cte(
            q,
            cte.cast(),
            read,
            w,
            max_copies as i64,
            pagg,
            explain_ref,
        )? {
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
}
