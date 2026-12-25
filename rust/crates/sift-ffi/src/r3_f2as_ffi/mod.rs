//! F2 Agg Scan/Preagg/TwoPreagg/Proj/Store live C-ABI FFI cutover (`r3_f2as_ffi`).
//!
//! Backed by safe Rust algorithms in `sift-f2-agg` with zero `longjmp` across Rust frames:
//! Throwing PostgreSQL runtime calls run inside `SIFT_HOST_TRY` wrappers in
//! `src/col/f2/agg/` and propagate status through `SiftErrBuf` to `SIFT_RS_CALL` trampolines.

pub mod agg_cohort_kmap_ffi;
pub mod agg_datum_sink;
pub mod agg_f2_state_ffi;
pub mod agg_plan_injective;
pub mod agg_pred_cost_ffi;
pub mod agg_qual_dim;
pub mod agg_read;
pub mod agg_scan_arms;
pub mod agg_small;
pub mod agg_table_arms;
pub mod agg_two_core_ffi;
pub mod agg_two_fill_ffi;
pub mod agg_two_fold_ffi;
pub mod agg_two_shared_ffi;
pub mod pg_leaf;
pub mod pg_leaf_ext;
pub mod preagg_live_elem;
pub mod proj_ctx_key;
pub mod proj_host_store;
pub mod proj_sort_exec;
pub mod proj_sort_ios;
pub mod proj_sort_open;
pub mod scan_am_exec;
pub mod scan_fetch_part;
pub mod scan_frontier;
pub mod scan_ord_cursor;
pub mod scan_ord_exec;
pub mod scan_ord_stream;
pub mod scan_rescan;
pub mod sink_ext_child;
pub mod sink_ext_core;
pub mod sink_ext_granule;
pub mod sink_ext_patch;
pub mod sink_ext_slice;
pub mod sink_ext_table;
pub mod store_ops_prefetch;
pub mod store_schema_ops;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

unsafe extern "C" {
    pub(crate) fn sift_host_pg_mcxt_delete(cx: *mut HostMemCtx, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_host_pg_mcxt_reset(cx: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
}

/// Reads the captured [`SiftStatus`] from `err` (`SiftStatus::Ok` when null).
#[inline]
pub(crate) fn err_status(err: *const SiftErrBuf) -> SiftStatus {
    if err.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: caller passes null or a valid readable `SiftErrBuf` header.
    SiftStatus::from_u32(unsafe { (*err).status })
}

/// Returns `true` when `err` already holds a non-`Ok` status.
#[inline]
pub(crate) fn err_failed(err: *const SiftErrBuf) -> bool {
    !err_status(err).is_ok()
}

/// Writes `val` to `out` when `err` succeeded and `out` is non-null, returning `err_status(err)`.
///
/// # Safety
/// `out` must be null or valid and writable; `err` must be null or a valid readable `SiftErrBuf`.
#[inline]
pub(crate) unsafe fn finish_out<T>(out: *mut T, err: *const SiftErrBuf, val: T) -> SiftStatus {
    let st = err_status(err);
    if st.is_ok() && !out.is_null() {
        // SAFETY: caller guarantees `out` is valid and writable.
        unsafe { *out = val };
    }
    st
}
pub mod agg_read_ext;
pub mod migrated_host_proj;
pub mod migrated_map_dpred;
pub mod migrated_ord_frontier;
pub mod migrated_ord_ops;
pub mod migrated_ord_ops2;
pub mod migrated_preagg_ord;
pub mod migrated_proj_am;
pub mod migrated_proj_ctx;
pub mod migrated_proj_sort;
pub mod migrated_qual_ops;
pub mod migrated_qual_store;
pub mod migrated_store_plan;
pub mod migrated_two_preagg;
pub mod migrated_zones_dyn;
pub mod pg_bridge_a;
pub mod pg_bridge_a2;
pub mod pg_bridge_a3;
pub mod pg_bridge_b;
pub mod pg_req;
pub mod scan_frontier_pin;
pub mod scan_ord_emit;
pub mod sink_ext_helpers;
pub mod trampolines;
pub mod trampolines_ext;
