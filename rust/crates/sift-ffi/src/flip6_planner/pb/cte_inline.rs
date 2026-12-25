//! Rust implementation of `cte_inline_ctes`, `mark_cte`, and `mark_scope_dimensions`
//! (replacing `op_cte` cases 5/6/7 C loops).

use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_host::SiftError;

use crate::planner_ir_ffi::cte_ffi::sift_rs_cte_copy_cap;

use super::refuse::agg_refuse_rs;
use super::{
    PBO_CTE_PG, PBO_LIST, PBO_MEM, PBO_PRED, PBQ_GUC_FLAGS, PBQ_QUERY_INFO, PBQ_QUERY_LISTS,
    SiftPbLeafArgs, list_len, list_member_ptr, list_nth, pb_op, pb_q, pg_lappend, pg_list_free,
    pg_mcxt_delete, pg_mcxt_switch, pg_pred,
};

const CTE_MAX_COPIES: i32 = 32;
const CTE_MAX_NESTED_COPIES: i32 = 8;
const CMD_SELECT: u64 = 1;
const CTE_MAT_NEVER: u64 = 1;
const CTE_MAT_ALWAYS: u64 = 2;
const AGG_REFUSE_JOIN: u32 = 12;

fn plain_agg_cte_body(body: *const c_void) -> bool {
    let qi = super::pb_q1(PBQ_QUERY_INFO, body.cast_mut());
    let ql = super::pb_q1(PBQ_QUERY_LISTS, body.cast_mut());
    if qi.u[0] != CMD_SELECT || !ql.p[7].is_null() {
        return false;
    }
    let mut rm = SiftPbLeafArgs::default();
    rm.u[0] = 28; // body->rowMarks == NIL
    rm.p[0] = body.cast_mut();
    if pb_op(PBO_CTE_PG, &mut rm).is_err() || rm.u[0] != 0 {
        return false;
    }
    (qi.u[1] & 1) != 0 || !ql.p[1].is_null() || !ql.p[2].is_null()
}

pub(crate) fn cte_inline_ctes_impl(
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
    pb_op(PBO_CTE_PG, &mut init)?;
    let with_qs = init.p[0];

    let gf = super::pb_q0(PBQ_GUC_FLAGS);
    let scope_en = (gf.u[0] & (1 << 3)) != 0;
    if !scope_only && scope_en {
        'outer: for i in 0..list_len(with_qs) {
            let wi = list_nth(with_qs, i);
            let ql = super::pb_q1(PBQ_QUERY_LISTS, wi);
            let ctes = ql.p[5];
            for j in 0..list_len(ctes) {
                let mut md = SiftPbLeafArgs::default();
                md.u[0] = 29; // check & optionally mark one scope dimension CTE
                md.p[0] = wi;
                md.p[1] = list_nth(ctes, j);
                md.p[2] = w;
                md.u[1] = u64::from(mark_dimensions);
                pb_op(PBO_CTE_PG, &mut md)?;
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
    pb_op(PBO_CTE_PG, &mut fin)
}

pub(crate) fn mark_cte_impl(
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
    pb_op(PBO_CTE_PG, &mut info)?;
    if info.u[0] == 0 {
        return Ok(());
    }
    let body = info.p[2];
    let n_body = info.i[1] as usize;
    let copies = info.i[0] as i32;
    // SAFETY: `PBO_CTE_PG` op 6 populates `n_body` elements in `info.p[0]` and `info.p[1]`.
    let bc = unsafe { super::pb_slice_ro::<i32>(info.p[0], n_body) };
    let be = unsafe { super::pb_slice_ro::<i32>(info.p[1], n_body) };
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
    let gf = super::pb_q0(PBQ_GUC_FLAGS);
    let explain_ref = (gf.u[0] & (1 << 8)) != 0;
    let mut fin = SiftPbLeafArgs::default();
    fin.u[0] = 7; // apply mark_cte decision with (max_copies, pagg, explain_ref)
    fin.p[0] = q;
    fin.p[1] = cte;
    fin.p[2] = read;
    fin.p[3] = w;
    fin.i[0] = max_copies as i64;
    fin.u[1] = u64::from(pagg) | (u64::from(explain_ref) << 1);
    pb_op(PBO_CTE_PG, &mut fin)?;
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
