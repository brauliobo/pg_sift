//! Live C-ABI cutover modules (`r3_apv_ffi`) for
//! `src/agg/{par,ht,distinct,filter,vexpr,expr}/**`.
//!
//! All pure compute, spill partitioning, hash-table interning, numeric/coalesce/vexpr
//! evaluation, filter compilation, and parallel coordinator state machines live in Rust.
//! Minimal PostgreSQL C trampolines wrap throwing PG calls with `SIFT_HOST_TRY`/`SIFT_RS_CALL`
//! so zero `siglongjmp` unwinds ever cross a Rust stack frame.

pub mod agg_root_ffi;
#[cfg(feature = "host-pg")]
pub mod approx_ffi;
#[cfg(feature = "host-pg")]
pub mod ast_bridge;
#[cfg(feature = "host-pg")]
pub mod col_scan_ffi;
#[cfg(feature = "host-pg")]
pub mod core_a;
#[cfg(feature = "host-pg")]
pub mod dim_cache_ffi;
#[cfg(feature = "host-pg")]
pub mod dim_cache_keyed_ffi;
#[cfg(feature = "host-pg")]
pub mod exec_ffi;
#[cfg(feature = "host-pg")]
pub mod exists_raise_ffi;
#[cfg(feature = "host-pg")]
pub mod explain_ffi;
pub mod expr_coal_cache;
pub mod expr_num;
pub mod filter_pg;
#[cfg(feature = "host-pg")]
pub mod gpu_ffi;
#[cfg(feature = "host-pg")]
pub mod group_ffi;
#[cfg(feature = "host-pg")]
pub mod group_order_api;
pub mod ht_generic;
pub mod ht_spill;
pub mod ht_spill_ffi;
pub mod ht_spill_iter;
#[cfg(feature = "host-pg")]
pub mod jsonb_check_ffi;
#[cfg(feature = "host-pg")]
pub mod jsonb_exact_ffi;
#[cfg(feature = "host-pg")]
pub mod jsonb_order_ffi;
#[cfg(feature = "host-pg")]
pub mod late_gates_ffi;
#[cfg(feature = "host-pg")]
pub mod lateral_keys_ffi;
#[cfg(feature = "host-pg")]
pub mod lateral_memo_ffi;
pub mod par_compute;
pub mod par_coord;
pub mod par_path_cost;
pub mod par_radix;
pub mod par_win;
#[cfg(feature = "host-pg")]
pub mod pipe_ffi;
#[cfg(feature = "host-pg")]
mod s1_ap;
#[cfg(feature = "host-pg")]
pub mod s1_exports;
pub mod s1_expr;
pub mod s1_filter;
pub mod s1_host;
#[cfg(feature = "host-pg")]
pub mod stream_ffi;
pub mod vexpr_ext;
#[cfg(feature = "host-pg")]
pub mod vexpr_ext_exec;
#[cfg(feature = "host-pg")]
pub mod vexpr_plan_ffi;

use core::ffi::{CStr, c_char};
use sift_abi::{SiftErrBuf, SiftStatus};

/// Writes `val` to `dst` if non-null.
///
/// # Safety
/// When non-null, `dst` must be valid for writes of `T`.
#[inline]
pub(crate) unsafe fn write_opt<T>(dst: *mut T, val: T) {
    // SAFETY: caller upholds non-null validity for `dst`.
    if let Some(p) = unsafe { dst.as_mut() } {
        *p = val;
    }
}

/// Converts a nullable C string pointer to `&str` (empty string if null or invalid UTF-8).
///
/// # Safety
/// When non-null, `p` must point to a valid NUL-terminated C string.
#[inline]
pub(crate) unsafe fn cstr_ref<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        return "";
    }
    // SAFETY: caller guarantees `p` is a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
}

/// Helper to populate a `SiftErrBuf` with status, message, and optional hint.
pub(crate) fn set_err(
    err: *mut SiftErrBuf,
    status: SiftStatus,
    msg: &str,
    hint: Option<&str>,
) -> SiftStatus {
    if err.is_null() {
        return status;
    }
    // SAFETY: caller passed a valid writable `SiftErrBuf`.
    let eb = unsafe { &mut *err };
    eb.status = status as u32;
    let mbytes = msg.as_bytes();
    let mlen = mbytes.len().min(eb.msg.len().saturating_sub(1));
    eb.msg[..mlen].copy_from_slice(&mbytes[..mlen]);
    eb.msg[mlen] = 0;
    eb.msg_len = mlen as u32;
    if let Some(h) = hint {
        let hbytes = h.as_bytes();
        let hlen = hbytes.len().min(eb.hint.len().saturating_sub(1));
        eb.hint[..hlen].copy_from_slice(&hbytes[..hlen]);
        eb.hint[hlen] = 0;
        eb.hint_len = hlen as u32;
    } else {
        eb.hint[0] = 0;
        eb.hint_len = 0;
    }
    eb.detail[0] = 0;
    eb.detail_len = 0;
    status
}
