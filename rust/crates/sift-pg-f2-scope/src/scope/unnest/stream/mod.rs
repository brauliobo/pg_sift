//! Folds the arms of a two-level aggregate in one scan of their widest arm.

mod codes;
pub(crate) mod covered;
mod key_column;
pub(crate) mod outer_shape;
pub(crate) mod scan;
mod target;

use super::two_plan::cov::{ts_can_add_inner, ts_cov_inner};
use sift_abi::handles::{SiftAggSpec, SiftTwoCoverage, TwoFold, TwoHash};
use sift_abi::{HostMemCtx, PgExprContext, PgList, PgTupleDesc};
use sift_pg_base::sys::pg::PlanState;

#[unsafe(no_mangle)]
pub extern "C" fn sift_two_stream_can_add(
    arms: Option<&PgList>,
    id_attnos: Option<&PgList>,
    cand: Option<&PlanState>,
    cand_id: i32,
    cx: Option<&HostMemCtx>,
) -> bool {
    unsafe {
        sift_pg_base::pg::entry::run(core::ptr::null_mut(), || -> Result<bool, sift_pg_base::pg::PgError> {
            let mut ok = false;
            ts_can_add_inner(arms, id_attnos, cand, cand_id, cx, &mut ok)?;
            Ok(ok)
        })
    }
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub extern "C" fn sift_two_stream_cov(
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
) -> *mut TwoFold {
    unsafe {
        sift_pg_base::pg::entry::run(core::ptr::null_mut(), || -> Result<*mut TwoFold, sift_pg_base::pg::PgError> {
            let mut fold = core::ptr::null_mut();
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
                &mut fold,
            )?;
            Ok(fold.cast())
        })
    }
}
