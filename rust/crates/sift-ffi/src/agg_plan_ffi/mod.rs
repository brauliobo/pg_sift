//! Wave 5C FFI exports for vectorized execution kernels, analytical costing,
//! cardinality estimation, hybrid scan chooser, scope declaration parser,
//! shape validators, refusal registry, and the PG-version-independent planner
//! bridge (`QueryIr` / `PlanDecision` / `CteTrialDriver`).

pub mod acc_wide;
#[cfg(feature = "host-pg")]
pub mod ap_fds;
#[cfg(feature = "host-pg")]
pub mod ap_host;
#[cfg(feature = "host-pg")]
mod ap_host_d;
#[cfg(feature = "host-pg")]
mod ap_host_e;
#[cfg(feature = "host-pg")]
pub(crate) mod ap_inlines;
#[cfg(feature = "host-pg")]
pub(crate) mod ap_pg_externs;
pub mod cal;
pub mod cost;
#[cfg(feature = "testing")]
pub mod cost_test;
pub mod distinct_du64g;
pub mod distinct_tiered;
pub mod distinct_u64;
pub mod filter_adapt;
pub mod hybrid;
pub mod planner;
pub mod rawkey;
pub mod scope;
#[cfg(feature = "host-pg")]
pub mod scope_abi;
#[cfg(feature = "host-pg")]
pub mod scope_compile_ffi;
#[cfg(feature = "host-pg")]
pub mod scope_dim_map;
#[cfg(feature = "host-pg")]
pub mod scope_dim_rt;
#[cfg(feature = "host-pg")]
pub mod scope_keys_cube;
#[cfg(feature = "host-pg")]
pub mod scope_lookup_graph;
#[cfg(feature = "host-pg")]
pub mod scope_lookup_map_rt;
#[cfg(feature = "host-pg")]
pub mod scope_map_ffi;
#[cfg(feature = "host-pg")]
pub mod scope_match_driver;
#[cfg(feature = "host-pg")]
pub mod scope_match_rt;
#[cfg(feature = "host-pg")]
pub mod scope_multi_driver;
#[cfg(feature = "host-pg")]
pub mod scope_periods_cover;
#[cfg(feature = "host-pg")]
pub mod scope_pg_ap;
#[cfg(feature = "host-pg")]
pub mod scope_pg_leaf;
#[cfg(feature = "host-pg")]
pub mod scope_plan_driver;
#[cfg(feature = "host-pg")]
pub mod scope_plan_ext_ffi;
pub mod scope_plan_match;
#[cfg(feature = "host-pg")]
pub mod scope_plan_path_rt;
#[cfg(feature = "host-pg")]
pub mod scope_route_host_rt;
#[cfg(feature = "host-pg")]
pub mod scope_scan;
#[cfg(feature = "host-pg")]
pub mod scope_scan_rt;
#[cfg(feature = "host-pg")]
pub mod scope_topk_route_ffi;
#[cfg(feature = "host-pg")]
pub mod scope_union_probe;
#[cfg(feature = "host-pg")]
pub mod scope_union_rt;
#[cfg(feature = "host-pg")]
pub mod scope_window;
pub mod shape_refuse;
pub mod tdigest;
pub mod tourn;
pub mod tourn_ffi;

use core::mem::{align_of, size_of};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free};

pub(crate) use crate::guard::{opt_slice as c_slice, opt_slice_mut as c_slice_mut};

/// Writes `val` to `out` when `out` is non-null.
///
/// # Safety
/// `out` must be null or point to valid writable memory for `T`.
#[inline]
pub(crate) unsafe fn write_opt<T>(out: *mut T, val: T) {
    // SAFETY: caller guarantees `out` is null or valid writable.
    if let Some(slot) = unsafe { out.as_mut() } {
        *slot = val;
    }
}

/// Dereferences a required non-null `*const T` or returns `SiftError::InvalidParam`.
///
/// # Safety
/// `p` must be null or point to a valid readable `T`.
#[inline]
pub(crate) unsafe fn req_ref<'a, T>(p: *const T, what: &str) -> Result<&'a T, SiftError> {
    // SAFETY: caller guarantees `p` is null or valid readable `T`.
    unsafe { p.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
        msg: format!("{what}: null pointer"),
    })
}

/// Dereferences a required non-null `*mut T` or returns `SiftError::InvalidParam`.
///
/// # Safety
/// `p` must be null or point to a valid writable `T`.
#[inline]
pub(crate) unsafe fn req_mut<'a, T>(p: *mut T, what: &str) -> Result<&'a mut T, SiftError> {
    // SAFETY: caller guarantees `p` is null or valid writable `T`.
    unsafe { p.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
        msg: format!("{what}: null pointer"),
    })
}

/// Regrows a host-`MemoryContext`-allocated C buffer (`*buf` of `*cap` elements) to hold `need`.
///
/// # Safety
/// `buf` must point to null or a buffer previously allocated by `sift_host_alloc` in `cxt`
/// containing at least `len <= *cap` initialized `T` elements.
pub(crate) unsafe fn host_regrow_in<T>(
    cxt: *mut HostMemCtx,
    buf: &mut *mut T,
    len: u32,
    cap: &mut u32,
    need: u32,
    first_cap: u32,
) {
    if need <= *cap {
        return;
    }
    let mut ncap = if *cap != 0 {
        cap.saturating_mul(2)
    } else {
        first_cap
    };
    while ncap < need {
        ncap = ncap.saturating_mul(2);
    }
    let bytes = (ncap as usize) * size_of::<T>();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` allocates in `cxt` wrapped in `SIFT_HOST_TRY`.
    let raw =
        unsafe { sift_host_alloc(cxt, ptr::null_mut(), bytes, align_of::<T>(), false, &mut eb) }
            .cast::<T>();
    if raw.is_null() {
        return;
    }
    if !buf.is_null() {
        if len > 0 {
            // SAFETY: old `*buf` holds `len <= *cap < ncap` initialized elements.
            unsafe { ptr::copy_nonoverlapping(*buf, raw, len as usize) };
        }
        // SAFETY: `*buf` was allocated by `sift_host_alloc`.
        unsafe { sift_host_free(buf.cast()) };
    }
    *buf = raw;
    *cap = ncap;
}
