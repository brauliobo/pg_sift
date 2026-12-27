//! Rust implementation of `cte_inline_ctes`, `mark_cte`, and `mark_scope_dimensions`
//! (replacing `op_cte` cases 5/6/7 C loops).

use super::backend;
use super::backend::query;
use crate::plan::pb::leaf_helpers::pb_slice_ro;
use core::ffi::c_void;

use sift_host::SiftError;

use crate::plan::cte::trial::sift_rs_cte_copy_cap;

use super::refuse::agg_refuse_rs;
use super::{SiftPbLeafArgs, list_len, list_nth};

use crate::plan::consts::{AGG_REFUSE_JOIN, CMD_SELECT, CTE_MAX_COPIES, CTE_MAX_NESTED_COPIES};

fn plain_agg_cte_body(body: *const c_void) -> bool {
    let qi = query::query_info(body.cast_mut());
    let ql = query::query_lists(body.cast_mut());
    if qi.command != CMD_SELECT || !ql.set_operations.is_null() {
        return false;
    }
    let mut rm = SiftPbLeafArgs::default();
    rm.u[0] = 28; // body->rowMarks == NIL
    rm.p[0] = body.cast_mut();
    if backend::cte_gsets::op_cte(&mut rm).is_err() || rm.u[0] != 0 {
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
    let mut init = SiftPbLeafArgs::default();
    init.u[0] = 5; // init CteWalk + run sift_cte_reads_scannable_walker -> returns with_queries
    init.p[0] = q;
    init.p[1] = w;
    init.u[1] = u64::from(scope_only);
    backend::cte_gsets::op_cte(&mut init)?;
    let with_qs = init.p[0];

    let gf = query::guc_flags();
    let scope_en = (gf.flags & (1 << 3)) != 0;
    if !scope_only && scope_en {
        'outer: for i in 0..list_len(with_qs) {
            let wi = list_nth(with_qs, i);
            let ql = query::query_lists(wi);
            let ctes = ql.ctes;
            for j in 0..list_len(ctes) {
                let mut md = SiftPbLeafArgs::default();
                md.u[0] = 29; // check & optionally mark one scope dimension CTE
                md.p[0] = wi;
                md.p[1] = list_nth(ctes, j);
                md.p[2] = w;
                md.u[1] = u64::from(mark_dimensions);
                backend::cte_gsets::op_cte(&mut md)?;
                if md.u[0] != 0 && !mark_dimensions {
                    break 'outer;
                }
            }
        }
    }
    let mut fin = SiftPbLeafArgs::default();
    fin.u[0] = 30; // cleanup proof_cx, hoist_reads, fence_rtes, clear_cte_memo
    fin.p[0] = q;
    fin.p[1] = w;
    fin.u[1] = u64::from(scope_only);
    backend::cte_gsets::op_cte(&mut fin)
}

pub fn mark_cte_impl(
    q: *mut c_void,
    cte: *mut c_void,
    read: *mut c_void,
    w: *mut c_void,
) -> Result<(), SiftError> {
    let mut info = SiftPbLeafArgs::default();
    info.u[0] = 6; // inspect cte/read/w; handles keep_materialized / keep_shared_non_scope_dim
    info.p[0] = q;
    info.p[1] = cte;
    info.p[2] = read;
    info.p[3] = w;
    backend::cte_gsets::op_cte(&mut info)?;
    if info.u[0] == 0 {
        return Ok(());
    }
    let body = info.p[2];
    let n_body = info.i[1] as usize;
    let copies = info.i[0] as i32;
    // SAFETY: `backend::cte_gsets::op_cte` op 6 populates `n_body` elements in `info.p[0]` and `info.p[1]`.
    let bc = unsafe { pb_slice_ro::<i32>(info.p[0], n_body) };
    let be = unsafe { pb_slice_ro::<i32>(info.p[1], n_body) };
    let max_copies = unsafe {
        sift_rs_cte_copy_cap(
            copies,
            bc.as_ptr(),
            be.as_ptr(),
            n_body as u32,
            CTE_MAX_COPIES,
            CTE_MAX_NESTED_COPIES,
        )
    };
    let pagg = plain_agg_cte_body(body);
    let gf = query::guc_flags();
    let explain_ref = (gf.flags & (1 << 8)) != 0;
    let mut fin = SiftPbLeafArgs::default();
    fin.u[0] = 7; // apply mark_cte decision with (max_copies, pagg, explain_ref)
    fin.p[0] = q;
    fin.p[1] = cte;
    fin.p[2] = read;
    fin.p[3] = w;
    fin.i[0] = max_copies as i64;
    fin.u[1] = u64::from(pagg) | (u64::from(explain_ref) << 1);
    backend::cte_gsets::op_cte(&mut fin)?;
    if fin.u[0] != 0 {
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
