//! Rust implementation of `cte_inline_ctes`, `mark_cte`, and `mark_scope_dimensions`
//! (replacing `op_cte` cases 5/6/7 C loops).

use super::backend;
use super::backend::query;
use crate::plan::pb::leaf_helpers::pb_slice_ro;
use core::ffi::c_void;

use sift_host::SiftError;

use crate::plan::cte::trial::sift_rs_cte_copy_cap;

use super::refuse::agg_refuse_rs;
use super::{list_len, list_nth};

use crate::plan::consts::{AGG_REFUSE_JOIN, CMD_SELECT, CTE_MAX_COPIES, CTE_MAX_NESTED_COPIES};

fn plain_agg_cte_body(body: *const c_void) -> bool {
    let qi = query::query_info(body.cast_mut());
    let ql = query::query_lists(body.cast_mut());
    if qi.command != CMD_SELECT || !ql.set_operations.is_null() {
        return false;
    }
    let mut rm = backend::cte_gsets::cte_dependencies::RowMarks::default();

    rm.query = body.cast_mut();
    if rm.execute().is_err() || rm.present != 0 {
        return false;
    }
    (qi.flags & 1) != 0 || !ql.groups.is_null() || !ql.grouping_sets.is_null()
}

pub fn cte_inline_ctes_impl(
    q: *mut c_void,
    w: *mut c_void,
    scope_only: bool,
    mark_dimensions: bool,
) -> Result<(), SiftError> {
    let mut init = backend::cte_gsets::InitWalk::default();

    init.query = q;
    init.walk = w;
    init.scope_only = u64::from(scope_only);
    init.execute()?;
    let with_qs = init.query;

    let gf = query::guc_flags();
    let scope_en = (gf.flags & (1 << 3)) != 0;
    if !scope_only && scope_en {
        'outer: for i in 0..list_len(with_qs) {
            let wi = list_nth(with_qs, i);
            let ql = query::query_lists(wi);
            let ctes = ql.ctes;
            for j in 0..list_len(ctes) {
                let mut md = backend::cte_gsets::cte_dependencies::PrepareProof::default();

                md.owner = wi;
                md.cte = list_nth(ctes, j);
                md.walk = w;
                md.flags = u64::from(mark_dimensions);
                md.execute()?;
                if md.valid != 0 && !mark_dimensions {
                    break 'outer;
                }
            }
        }
    }
    let mut fin = backend::cte_gsets::cte_dependencies::EndProof::default();

    fin.owner = q;
    fin.walk = w;
    fin.flags = u64::from(scope_only);
    fin.execute()
}

pub fn mark_cte_impl(
    q: *mut c_void,
    cte: *mut c_void,
    read: *mut c_void,
    w: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut info = backend::cte_gsets::ReadCte::default();

        info.query = q;
        info.cte = cte;
        info.reader = read;
        info.walk = w;
        info.execute()?;
        if info.accepted == 0 {
            return Ok(());
        }
        let body = info.reader;
        let n_body = info.count as usize;
        let copies = info.index as i32;
        let bc = pb_slice_ro::<i32>(info.query, n_body);
        let be = pb_slice_ro::<i32>(info.cte, n_body);
        let max_copies = sift_rs_cte_copy_cap(
            copies,
            bc.as_ptr(),
            be.as_ptr(),
            n_body as u32,
            CTE_MAX_COPIES,
            CTE_MAX_NESTED_COPIES,
        );
        let pagg = plain_agg_cte_body(body);
        let gf = query::guc_flags();
        let explain_ref = (gf.flags & (1 << 8)) != 0;
        let mut fin = backend::cte_gsets::InlineCte::default();

        fin.query = q;
        fin.cte = cte;
        fin.reader = read;
        fin.walk = w;
        fin.matches = max_copies as i64;
        fin.flags = u64::from(pagg) | (u64::from(explain_ref) << 1);
        fin.execute()?;
        if fin.accepted != 0 {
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
