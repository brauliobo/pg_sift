//! Live C-ABI cutover modules for aggregate execution, two-level, window,
//! Top-N, first, group, OSA, pipe, and GPU (`r3_aex_ffi`).
//!
//! All PostgreSQL callbacks and `ereport` paths stay in minimal control-flow-inverted
//! C trampolines (`src/agg/exec/r3_aex_shells*.c`) using `SIFT_HOST_TRY`/`SIFT_RS_CALL`
//! So zero `siglongjmp` unwinds ever cross a Rust stack frame.

pub(crate) use crate::r3_core_ffi::cachebudget_ops::sift_cache_delete_context;
pub(crate) use crate::r3_core_ffi::crt::cache_prog::sift_cache_free;
pub mod agg_abi;
pub mod agg_tail_ffi;
pub mod argext_ffi;
#[cfg(feature = "host-pg")]
pub mod c_api;
pub mod c_bridges;
pub mod explain_stats;
pub mod first_exec;
pub mod gpu_conn_api;
pub mod gpu_local;
pub mod gpu_query_api;
pub mod gpu_query_compile;
pub mod gpu_scan;
pub mod gpu_scan_api;
pub mod gpu_slot;
pub mod gpu_wire;
pub mod gpu_worker;
pub mod gpu_worker_api;
pub mod group_abi;
pub mod group_cells;
pub mod group_dist;
pub mod group_dist_fused;
pub mod group_dist_ops;
pub mod group_dist_tiered;
pub mod group_rows;
pub mod group_rows_abi;
pub mod group_rows_replay;
pub mod group_spill;
pub mod group_spill_abi;
pub mod group_spill_ops;
pub mod group_topk;
#[cfg(feature = "host-pg")]
pub mod handles;
#[cfg(feature = "host-pg")]
pub mod host_shims;
pub(crate) mod leaf;
pub mod open_scan_ffi;
pub mod par_exec_bridges;
pub mod par_kinds_ffi;
pub mod par_pin_ffi;
pub mod par_run_ffi;
pub mod par_run_fill_ffi;
pub mod par_threads;
pub mod par_win_slots;
pub mod pct;
pub mod pipe_gate;
pub mod pipe_payload;
pub mod star_lazy_index_ffi;
pub mod stream_exec;
pub mod topn_rows;
pub mod topn_rows_filter;
pub mod topn_scan;
pub mod topn_topk_run;
pub mod two_abi;
pub mod two_compile_api;
#[cfg(feature = "host-pg")]
pub mod two_direct;
pub mod two_disjoint_api;
pub mod two_exec_api;
pub mod two_fold;
pub mod two_hash;
pub mod two_hash_spill;
pub mod two_join;
pub mod two_join_api;
#[cfg(feature = "host-pg")]
pub mod two_ops;
#[cfg(feature = "host-pg")]
pub(crate) mod two_ops_exec;
pub mod two_plan_api;
pub mod two_plan_ffi;
pub mod two_preagg_api;
pub mod two_spine_api;
pub mod unnest_cells;
pub mod unnest_emit;
pub mod unnest_leaf_ffi;
pub mod unnest_plan_ffi;
pub mod unnest_test;
pub mod vet;
pub mod win_frame;
pub mod win_frame_eval;
pub mod win_partsort;
pub mod win_partsort_exec;
pub mod win_plan_ffi;
pub mod win_regroup;
pub mod win_spill;
pub mod window_abi;
pub mod window_exec;
pub mod window_rolling;
pub mod window_step;

use core::ffi::c_void;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::simd_ffi::agg_kern::SiftAggKernels;

unsafe extern "C" {
    pub(crate) static sift_aggk: *const u8;
    pub fn sift_r3_mcxt_reset(cx: *mut HostMemCtx);
    pub fn sift_r3_mcxt_delete(cx: *mut HostMemCtx);
    pub(crate) fn sift_host_mcxt_register_cb(
        cx: *mut HostMemCtx,
        func: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
pub(crate) unsafe fn sift_dir_free(snap: *mut c_void) {
    // SAFETY: caller passes a valid `SiftDirSnapshot *` from `sift_dir_read`.
    unsafe { crate::r3_f1_ct_ffi::core_f1_store_ops::sift_dir_free(snap.cast()) };
}

#[inline]
pub(crate) unsafe fn aggk() -> &'static SiftAggKernels {
    // SAFETY: `sift_aggk` is initialized at library load to a valid `SiftAggKernels` table.
    unsafe { &*sift_aggk.cast::<SiftAggKernels>() }
}

/// Converts a nullable C pointer + count into a slice (empty when null or zero-length).
///
/// # Safety
/// When `ptr` is non-null and `len > 0`, `ptr` must point to `len` initialized `T` elements.
#[inline]
pub(crate) unsafe fn opt_slice<'a, T>(ptr: *const T, len: usize) -> &'a [T] {
    if len == 0 || ptr.is_null() {
        &[]
    } else {
        // SAFETY: caller guarantees `ptr` covers `len` readable elements.
        unsafe { core::slice::from_raw_parts(ptr, len) }
    }
}

/// Builds a `CSiftStrView` pointing into `bytes` (inline for `<= 12` bytes, borrowed pointer otherwise).
#[inline]
pub(crate) fn make_strview(bytes: &[u8]) -> crate::agg_exec_f2_ffi::CSiftStrView {
    let mut sv = crate::agg_exec_f2_ffi::CSiftStrView::empty();
    sv.len = bytes.len() as u32;
    if bytes.len() <= 12 {
        let p = bytes.len().min(4);
        sv.prefix[..p].copy_from_slice(&bytes[..p]);
        if bytes.len() > 4 {
            let mut tail = [0u8; 8];
            tail[..bytes.len() - 4].copy_from_slice(&bytes[4..]);
            sv.u = crate::agg_exec_f2_ffi::CSiftStrViewTail {
                offset: u64::from_ne_bytes(tail),
            };
        }
    } else {
        sv.prefix.copy_from_slice(&bytes[..4]);
        sv.u = crate::agg_exec_f2_ffi::CSiftStrViewTail {
            ptr: bytes.as_ptr().cast(),
        };
    }
    sv
}

pub use crate::r3_col_ffi::pg_prim::{
    sift_cpg_mcxt_current as sift_r3_mcxt_current, sift_cpg_mcxt_switch as sift_r3_mcxt_switch,
};
