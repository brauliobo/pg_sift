//! Folds the arms of a two-level aggregate in one scan of their widest arm.

mod codes;
pub(crate) mod covered;
mod key_column;
pub(crate) mod outer_shape;
pub(crate) mod scan;
mod target;

use super::two_plan::cov::{ts_can_add_inner, ts_cov_inner};
use core::ffi::c_void;
use sift_abi::handles::{SiftAggSpec, SiftTwoCoverage, TwoFold, TwoHash};
use sift_abi::{HostMemCtx, PgExprContext, PgList, PgTupleDesc, SiftErrBuf, SiftStatus};
use sift_pg_base::sys::pg::PlanState;

pub extern "C" fn sift_rs_two_stream_can_add(
    arms: Option<&PgList>,
    id_attnos: Option<&PgList>,
    cand: Option<&PlanState>,
    cand_id: i32,
    cx: Option<&HostMemCtx>,
    ok_out: &mut bool,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    let err_p = err.map_or(core::ptr::null_mut(), core::ptr::from_mut);
    sift_pg_base::ffi_guard!(err_p, { ts_can_add_inner(arms, id_attnos, cand, cand_id, cx, ok_out) })
}
pub extern "C" fn sift_rs_two_stream_cov(
    spec: Option<&SiftAggSpec>,
    inputs: Option<&PgList>,
    arms: Option<&PgList>,
    id_attnos: Option<&PgList>,
    dim: Option<&PgList>,
    spine: Option<&PlanState>,
    fold_cx: &PgExprContext,
    hash_cx: Option<&PgExprContext>,
    cx: Option<&HostMemCtx>,
    desc: Option<&PgTupleDesc>,
    shared_hash: Option<&mut TwoHash>,
    existing_fold: Option<&mut TwoFold>,
    cov: Option<&SiftTwoCoverage>,
    streamed: Option<&mut i32>,
    fold_out: &mut *mut c_void,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    let err_p = err.map_or(core::ptr::null_mut(), core::ptr::from_mut);
    sift_pg_base::ffi_guard!(err_p, {
        ts_cov_inner(
            spec,
            inputs,
            arms,
            id_attnos,
            dim,
            spine,
            fold_cx,
            hash_cx,
            cx,
            desc,
            shared_hash,
            existing_fold,
            cov,
            streamed,
            fold_out,
        )
    })
}
