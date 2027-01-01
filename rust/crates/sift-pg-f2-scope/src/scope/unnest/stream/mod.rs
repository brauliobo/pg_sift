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

pub unsafe extern "C" fn sift_rs_two_stream_can_add(
    arms: *mut PgList,
    id_attnos: *mut PgList,
    cand: *mut PlanState,
    cand_id: i32,
    cx: *mut HostMemCtx,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    sift_pg_base::ffi_guard!(err, { unsafe { ts_can_add_inner(arms, id_attnos, cand.cast(), cand_id, cx, ok_out) } })
}
pub unsafe extern "C" fn sift_rs_two_stream_cov(
    spec: *const SiftAggSpec,
    inputs: *mut PgList,
    arms: *mut PgList,
    id_attnos: *mut PgList,
    dim: *mut PgList,
    spine: *mut PlanState,
    fold_cx: *mut PgExprContext,
    hash_cx: *mut PgExprContext,
    cx: *mut HostMemCtx,
    desc: *mut PgTupleDesc,
    shared_hash: *mut TwoHash,
    existing_fold: *mut TwoFold,
    cov: *const SiftTwoCoverage,
    streamed: *mut i32,
    fold_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    sift_pg_base::ffi_guard!(err, {
        unsafe {
            ts_cov_inner(
                spec.cast(),
                inputs.cast(),
                arms,
                id_attnos,
                dim.cast(),
                spine.cast(),
                &*fold_cx,
                hash_cx.as_ref(),
                cx,
                desc.cast(),
                shared_hash.cast(),
                existing_fold.cast(),
                cov.cast(),
                streamed,
                fold_out,
            )
        }
    })
}
