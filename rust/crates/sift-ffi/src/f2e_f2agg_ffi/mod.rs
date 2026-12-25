//! Live C-ABI FFI cutover for `src/col/f2/pred/`,
//! `src/col/f2/agg/proj/`, `src/col/f2/{scan,store,sink}/`, and root
//! `src/col/f2/agg/{scan,zones,card,synopsis,totals,preagg,map_preagg,two_preagg}*.c`.
//!
//! Portable modules (`pred_ext`) compile for all hosts (`host-pg` and `host-embed`);
//! PostgreSQL-backed modules are gated behind `#[cfg(feature = "host-pg")]`.

#[cfg(feature = "host-pg")]
pub mod check_aux_api;
pub mod check_aux_ffi;
pub mod pred_ext;
pub mod store_prune;

#[cfg(feature = "host-pg")]
pub(crate) mod abi_readers;
#[cfg(feature = "host-pg")]
pub mod agg_source_batch;
#[cfg(feature = "host-pg")]
pub mod agg_totals;
#[cfg(feature = "host-pg")]
pub mod card_mstats;
#[cfg(feature = "host-pg")]
pub mod card_shm;
#[cfg(feature = "host-pg")]
pub mod col_delta_ffi;
#[cfg(feature = "host-pg")]
pub mod colstat;
#[cfg(feature = "host-pg")]
pub mod derived_keys_bind_ffi;
#[cfg(feature = "host-pg")]
pub mod f2_root_ffi;
#[cfg(feature = "host-pg")]
pub(crate) mod leaf_bridge;
#[cfg(feature = "host-pg")]
pub(crate) mod leaf_f2e;
#[cfg(feature = "host-pg")]
pub mod map_abi;
#[cfg(feature = "host-pg")]
pub mod map_bind_ffi;
#[cfg(feature = "host-pg")]
pub mod map_bound_ffi;
#[cfg(feature = "host-pg")]
pub mod map_contract_ffi;
#[cfg(feature = "host-pg")]
pub mod map_cover_ffi;
#[cfg(feature = "host-pg")]
pub mod map_dim_ffi;
#[cfg(feature = "host-pg")]
pub mod map_emit_ffi;
#[cfg(feature = "host-pg")]
pub mod map_fold_ffi;
#[cfg(feature = "host-pg")]
pub(crate) mod map_helpers;
#[cfg(feature = "host-pg")]
pub mod map_kmap_ffi;
#[cfg(feature = "host-pg")]
pub mod map_preagg_month_day;
#[cfg(feature = "host-pg")]
pub mod preagg_cells;
#[cfg(feature = "host-pg")]
pub mod preagg_core_ffi;
#[cfg(feature = "host-pg")]
pub mod preagg_cost_hdr;
#[cfg(feature = "host-pg")]
pub mod preagg_count;
#[cfg(feature = "host-pg")]
pub mod preagg_dist;
#[cfg(feature = "host-pg")]
pub mod preagg_elem;
#[cfg(feature = "host-pg")]
pub mod preagg_elem_month;
#[cfg(feature = "host-pg")]
pub mod preagg_elem_where;
#[cfg(feature = "host-pg")]
pub mod preagg_filter;
#[cfg(feature = "host-pg")]
pub mod preagg_live_ffi;
#[cfg(feature = "host-pg")]
pub mod preagg_map;
#[cfg(feature = "host-pg")]
pub mod preagg_patch;
#[cfg(feature = "host-pg")]
pub mod preagg_scope;
#[cfg(feature = "host-pg")]
pub mod preagg_soa;
#[cfg(feature = "host-pg")]
pub mod preagg_source_plan_ffi;
#[cfg(feature = "host-pg")]
pub mod preagg_source_preds;
#[cfg(feature = "host-pg")]
pub mod preagg_time;
#[cfg(feature = "host-pg")]
pub mod pred;
#[cfg(feature = "host-pg")]
pub mod proj_merge;
#[cfg(feature = "host-pg")]
pub mod scan_bridge;
#[cfg(feature = "host-pg")]
pub mod scan_chunk_filter;
#[cfg(feature = "host-pg")]
pub mod scan_fill_ffi;
#[cfg(feature = "host-pg")]
pub mod scan_topn_unnest_ffi;
#[cfg(feature = "host-pg")]
pub mod scan_verdict;
#[cfg(feature = "host-pg")]
pub mod scan_zones;
#[cfg(feature = "host-pg")]
pub mod sink_ext_image;
#[cfg(feature = "host-pg")]
pub mod synopsis;
#[cfg(feature = "host-pg")]
pub mod two_preagg_star_read;
#[cfg(feature = "host-pg")]
pub mod unit_zones;

use core::ffi::c_void;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf};

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_realloc};

/// Allocates `bytes` (at least 1 byte) in host memory context `cx` (or `CurrentMemoryContext`
/// when null) without ever `longjmp`ing across Rust frames.
///
/// # Safety
/// `cx` must be null or a valid host `MemoryContext`.
#[inline]
pub(crate) unsafe fn host_alloc_in(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` wraps host memory allocation in `SIFT_HOST_TRY` / `SQ_TRY`.
    unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), align, zero, &mut eb) }
}

/// Reallocates `ptr` to `new_bytes` (at least 1 byte) without `longjmp`ing across Rust frames.
///
/// # Safety
/// `ptr` must be a live pointer previously returned by the host allocator.
#[inline]
pub(crate) unsafe fn host_realloc_ptr(ptr: *mut c_void, new_bytes: usize) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_realloc` wraps `repalloc` in `SIFT_HOST_TRY`.
    unsafe { sift_host_realloc(ptr, ptr::null_mut(), new_bytes.max(1), &mut eb) }
}

/// Frees a host-allocated pointer (no-op when null).
///
/// # Safety
/// `p` must be null or a live pointer allocated by the host allocator.
#[inline]
pub(crate) unsafe fn host_free_ptr(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: caller guarantees `p` was allocated by the host allocator.
        unsafe { sift_host_free(p) };
    }
}

pub(crate) use crate::guard::{
    opt_slice as slice_from_raw_opt, opt_slice_mut as slice_from_raw_mut_opt,
};
pub use sift_abi::pg::PG_MAX_ALLOC_SIZE;
pub(crate) use sift_f2_agg::pred_ext::fnv1a_64;

/// SplitMix64 / Murmur3 fmix64 finalizer (`sift_fmix64` in `src/core/hash.h`).
#[inline]
pub(crate) const fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^ (k >> 33)
}

/// PostgreSQL total float8 order: NaN is greatest and equal to itself.
#[inline]
pub(crate) fn pg_f8_cmp(a: f64, b: f64) -> i32 {
    if a.is_nan() {
        return if b.is_nan() { 0 } else { 1 };
    }
    if b.is_nan() {
        return -1;
    }
    if a < b {
        -1
    } else if a > b {
        1
    } else {
        0
    }
}

/// Allocates a typed array of `n` elements in `cx` via `host_alloc_in`.
///
/// # Safety
/// Caller must pass a valid host memory context (or null for `CurrentMemoryContext`).
#[inline]
pub(crate) unsafe fn host_alloc_typed<T>(
    cx: *mut HostMemCtx,
    n: usize,
    align: usize,
    zero: bool,
) -> *mut T {
    // SAFETY: delegates to `host_alloc_in`.
    unsafe { host_alloc_in(cx, n * core::mem::size_of::<T>(), align, zero) }.cast::<T>()
}

/// Constructs a `CSiftVec` with zeroed optional fields.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) const fn make_sift_vec(
    data: *mut c_void,
    valid: *mut u64,
    len: u16,
    all_valid: bool,
    dense: bool,
    r#type: u32,
    dict: *const c_void,
) -> crate::agg_exec_f2_ffi::CSiftVec {
    crate::agg_exec_f2_ffi::CSiftVec {
        data,
        valid,
        sel: ptr::null_mut(),
        len,
        all_valid,
        dense,
        r#type,
        scale: 0,
        nan: ptr::null(),
        dict,
        typid: 0,
        typlen: 0,
        typbyval: false,
    }
}

/// Ensures `*buf` holds at least `need` `u32` entries in `pcx`, updating `*cap`.
///
/// # Safety
/// `buf` and `cap` must be valid writable pointers; `pcx` valid or null.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn ensure_u32_buf(
    pcx: *mut HostMemCtx,
    buf: *mut *mut u32,
    cap: *mut u32,
    need: u32,
) -> bool {
    // SAFETY: caller guarantees `cap` and `buf` are valid.
    let cur_cap = unsafe { *cap };
    if need <= cur_cap {
        return true;
    }
    let bytes = (need as usize) * core::mem::size_of::<u32>();
    // SAFETY: `buf` is valid.
    let old_ptr = unsafe { *buf };
    let new_ptr = if old_ptr.is_null() {
        // SAFETY: allocates in `pcx`.
        unsafe { host_alloc_in(pcx, bytes, 4, false) }
    } else {
        // SAFETY: reallocates existing host buffer.
        unsafe { host_realloc_ptr(old_ptr.cast::<c_void>(), bytes) }
    }
    .cast::<u32>();
    if new_ptr.is_null() {
        return false;
    }
    // SAFETY: updates caller pointers.
    unsafe {
        *buf = new_ptr;
        *cap = need;
    }
    true
}

/// Returns the bin stride for a truncated timestamp/date preagg dimension kind.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) const fn preagg_trunc_stride(kind: u8) -> i64 {
    sift_f2_agg::preagg::source_rank::preagg_trunc_stride(kind)
}

/// Looks up `(ptr, len)` for dictionary key `key` in `dict`, returning `None` if out of range.
///
/// # Safety
/// `dict.off` and `dict.bytes` must be valid when non-null for `dict.n` entries.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn dict_lookup_str(
    dict: &crate::flip5_agg_exec::CSiftGranuleDict,
    key: i64,
) -> Option<(*const core::ffi::c_char, u32)> {
    if key < 0 || (key as u64) >= u64::from(dict.n) || dict.off.is_null() || dict.bytes.is_null() {
        return None;
    }
    let code = key as usize;
    // SAFETY: `code + 1 <= dict.n`.
    unsafe {
        let off = *dict.off.add(code);
        let end = *dict.off.add(code + 1);
        Some((dict.bytes.add(off as usize), end - off))
    }
}

#[cfg(feature = "host-pg")]
pub(crate) use abi_readers::*;
#[cfg(feature = "host-pg")]
pub(crate) use map_helpers::*;
