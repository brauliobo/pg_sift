//! Thin C-ABI wrappers for integer `column = ANY(array)` set indexing and filtering
//! backed by `#![forbid(unsafe_code)]` `sift_agg_exec::inset`.

use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_agg_exec::inset::{
    INSET_PLAIN_LIMIT, inset_filter_bitmap, inset_populate, inset_sort_dedup, inset_table_dims,
    inset_types_ok,
};

use crate::agg::exec::abi::vec::{CSiftVec, SVEC_I32};
use crate::c_host::sift_host_alloc;

#[allow(unused_imports)]
use crate::abi::consts::MAX_ALLOC_SIZE;

/// C-ABI mirror of `SiftAggInSet` in `src/agg/inset/inset.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggInSet {
    pub slot: i32,
    pub n: i32,
    pub vals: *const i64,
    pub vmin: i64,
    pub vmax: i64,
    pub bloom: *mut u64,
    pub bloom_mask: u32,
    pub table: *mut i64,
    pub table_mask: u32,
    pub has_empty: bool,
}

use crate::agg::exec::abi::handles::sift_r3_agv_work_mem_kb;

/// Builds the blocked bloom filter and open-addressed hash table for `SiftAggInSet`.
///
/// # Safety
/// `s` must point to a valid `CSiftAggInSet` with `vals[..n]` ascending distinct `i64`s.
pub unsafe extern "C" fn sift_rs_agg_inset_index(
    keep: *mut HostMemCtx,
    s: *mut CSiftAggInSet,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `s` is valid and `vals` has `n` elements when `n > 0`.
    let set = unsafe { &mut *s };
    let vals = if set.n > 0 && !set.vals.is_null() {
        // SAFETY: `vals` has `set.n` ascending distinct elements.
        unsafe { slice::from_raw_parts(set.vals, set.n as usize) }
    } else {
        &[]
    };
    if let (Some(&first), Some(&last)) = (vals.first(), vals.last()) {
        set.vmin = first;
        set.vmax = last;
    } else {
        set.vmin = i64::MAX;
        set.vmax = i64::MIN;
    }
    set.bloom = ptr::null_mut();
    set.table = ptr::null_mut();
    set.has_empty = false;
    if set.n <= INSET_PLAIN_LIMIT {
        return SiftStatus::Ok;
    }

    let (words, cap) = inset_table_dims(set.n as u32);
    // SAFETY: reads PostgreSQL `work_mem` global.
    let wm_bytes = (unsafe { sift_r3_agv_work_mem_kb() }.max(0) as usize).saturating_mul(1024);
    let table_bytes = (cap as usize).saturating_mul(core::mem::size_of::<i64>());
    if table_bytes > MAX_ALLOC_SIZE.min(wm_bytes) {
        return SiftStatus::Ok;
    }

    let bloom_bytes = (words as usize) * core::mem::size_of::<u64>();
    // SAFETY: allocates zeroed bloom buffer and open-addressed table in `keep` under `SIFT_HOST_TRY`.
    let (bloom, table) = unsafe {
        let bloom = sift_host_alloc(keep, ptr::null_mut(), bloom_bytes, 8, true, err);
        if bloom.is_null() {
            return SiftStatus::ErrOom;
        }
        let table = sift_host_alloc(keep, ptr::null_mut(), table_bytes, 8, false, err);
        if table.is_null() {
            return SiftStatus::ErrOom;
        }
        (bloom.cast::<u64>(), table.cast::<i64>())
    };
    set.bloom = bloom;
    set.bloom_mask = words - 1;
    set.table = table;
    set.table_mask = cap - 1;

    // SAFETY: `bloom` and `table` were allocated with `words` and `cap` elements.
    let (bloom_s, table_s) = unsafe {
        (
            slice::from_raw_parts_mut(bloom, words as usize),
            slice::from_raw_parts_mut(table, cap as usize),
        )
    };
    set.has_empty = inset_populate(vals, bloom_s, table_s);
    SiftStatus::Ok
}

/// Filters `out` bitmap over `n` rows of `col` by membership in `s` (`sift_agg_inset_filter`).
///
/// # Safety
/// `s`, `col`, and `out[..ceil(n/64)]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_inset_filter(
    s: *const CSiftAggInSet,
    col: *const CSiftVec,
    n: u16,
    out: *mut u64,
    left: u16,
) -> u16 {
    let n_u = usize::from(n);
    let words = n_u.div_ceil(64);
    if words == 0 {
        return left;
    }
    // SAFETY: caller guarantees valid `s`, `col`, `out[..words]`, and `vec.data[..n]`.
    let (set, vals, bloom, table, valid, d32, d64, out_s) = unsafe {
        let set = &*s;
        let vec = &*col;
        let vals = if set.n > 0 && !set.vals.is_null() {
            slice::from_raw_parts(set.vals, set.n as usize)
        } else {
            &[]
        };
        let (bloom, table) = if !set.bloom.is_null() && !set.table.is_null() {
            (
                Some(slice::from_raw_parts(
                    set.bloom,
                    (set.bloom_mask as usize) + 1,
                )),
                Some(slice::from_raw_parts(
                    set.table,
                    (set.table_mask as usize) + 1,
                )),
            )
        } else {
            (None, None)
        };
        let valid = (!vec.valid.is_null()).then(|| slice::from_raw_parts(vec.valid, words));
        let (d32, d64) = if vec.r#type == SVEC_I32 {
            (
                Some(slice::from_raw_parts(vec.data.cast::<i32>(), n_u)),
                None,
            )
        } else {
            (
                None,
                Some(slice::from_raw_parts(vec.data.cast::<i64>(), n_u)),
            )
        };
        let out_s = slice::from_raw_parts_mut(out, words);
        (set, vals, bloom, table, valid, d32, d64, out_s)
    };
    inset_filter_bitmap(
        set.vmin,
        set.vmax,
        set.has_empty,
        vals,
        bloom,
        table,
        valid,
        d32,
        d64,
        out_s,
        left,
    )
}

/// Sorts and deduplicates `vals[..len]` in place, returning the distinct count.
///
/// # Safety
/// `vals` must point to `len` writable `i64` elements when `len > 0`.
pub unsafe extern "C" fn sift_rs_agg_inset_sort_dedup(vals: *mut i64, len: i32) -> i32 {
    if len <= 1 || vals.is_null() {
        return len.max(0);
    }
    // SAFETY: caller guarantees `vals[..len]` is writable.
    let s = unsafe { slice::from_raw_parts_mut(vals, len as usize) };
    inset_sort_dedup(s) as i32
}

/// Validates whether `arr_elem` and `vartype` are compatible integer/date/timestamp types.
pub extern "C" fn sift_rs_agg_inset_types_ok(arr_elem: u32, vartype: u32) -> bool {
    inset_types_ok(arr_elem, vartype)
}

/// Helper kept for shared FFI pointer conversions.
#[allow(dead_code)]
pub(crate) fn ptr_nonnull<T>(p: *const T) -> *const c_void {
    p.cast()
}
