//! Thin C-ABI FFI bridge for `src/agg/distinct/u64.h`, backed by
//! `#![forbid(unsafe_code)]` `sift_planner::distinct_u64`.

use core::ffi::c_void;

pub use sift_planner::distinct_u64::{
    DU64_FIRST_CAP, DistinctU64Core, SiftDuPair, SiftDuStats, dedup_into, du64_mix, du64_pair_hash,
    rehash_entries,
};

use crate::agg::plan::common::{c_slice, c_slice_mut};

/// Opaque FFI handle wrapping `DistinctU64Core`.
#[derive(Debug)]
pub struct SiftRsDistinctU64(pub(crate) DistinctU64Core);

/// Deduplicates non-zero `vals[..n]` into open-addressed `tab[..cap]` (`sift_du64_dedup_slice`).
///
/// # Safety
/// `tab` must have `cap` (power of 2) writable `u64`s; `vals` must have `n` readable `u64`s.
pub unsafe extern "C" fn sift_du64_dedup_slice(
    tab: *mut u64,
    cap: u64,
    vals: *const u64,
    n: u32,
) -> u32 {
    // SAFETY: caller guarantees `tab[..cap]` and `vals[..n]` are valid when non-null/non-zero.
    let (tab_s, val_s) = unsafe { (c_slice_mut(tab, cap as usize), c_slice(vals, n as usize)) };
    dedup_into(
        tab_s,
        val_s,
        |&v| v == 0,
        |&v| v == 0,
        |a, b| a == b,
        |&v| du64_mix(v) as usize,
        |_| {},
    )
}

/// Rehashes `src[..scap]` into empty `dst[..dcap]` (`sift_du64_rehash`).
///
/// # Safety
/// `dst` holds `dcap` (power of 2) zeroed `u64`s; `src` holds `scap` readable `u64`s.
pub unsafe extern "C" fn sift_du64_rehash(dst: *mut u64, dcap: u64, src: *const u64, scap: u64) {
    // SAFETY: caller guarantees `dst[..dcap]` and `src[..scap]` are valid.
    let (d, s) = unsafe { (c_slice_mut(dst, dcap as usize), c_slice(src, scap as usize)) };
    rehash_entries(d, s, |&v| v == 0, |&v| du64_mix(v));
}

/// Rehashes `src[..scap]` pairs into empty `dst[..dcap]` (`sift_du64g_rehash`).
///
/// # Safety
/// `dst` holds `dcap` (power of 2) zeroed `SiftDuPair`s; `src` holds `scap` readable pairs.
pub unsafe extern "C" fn sift_du64g_rehash(
    dst: *mut SiftDuPair,
    dcap: u64,
    src: *const SiftDuPair,
    scap: u64,
) {
    // SAFETY: caller guarantees `dst[..dcap]` and `src[..scap]` are valid.
    let (d, s) = unsafe { (c_slice_mut(dst, dcap as usize), c_slice(src, scap as usize)) };
    rehash_entries(d, s, |e| e.gid1 == 0, |e| du64_pair_hash(e.val, e.gid1 - 1));
}

/// Deduplicates `p[..n]` in-place using open-addressed `tab[..cap]` (`sift_du64g_dedup_bucket`).
///
/// # Safety
/// `tab` holds `cap` (power of 2) `SiftDuPair`s; `p` holds `n` mutable `SiftDuPair`s.
pub unsafe extern "C" fn sift_du64g_dedup_bucket(
    tab: *mut SiftDuPair,
    cap: u64,
    p: *mut SiftDuPair,
    n: u32,
) -> u32 {
    // SAFETY: caller guarantees `tab[..cap]` and `p[..n]` are valid.
    let (tab_s, p_s) = unsafe { (c_slice_mut(tab, cap as usize), c_slice_mut(p, n as usize)) };
    if tab_s.is_empty() || p_s.is_empty() {
        return 0;
    }
    let mut kept = Vec::with_capacity(p_s.len());
    let out = dedup_into(
        tab_s,
        p_s,
        |_| false,
        |e| e.gid1 == 0,
        |a, b| a.val == b.val && a.gid1 == b.gid1,
        |e| e.h32 as usize,
        |&e| kept.push(e),
    );
    p_s[..kept.len()].copy_from_slice(&kept);
    out
}

/// Creates a new `SiftRsDistinctU64`.
pub extern "C" fn sift_rs_du64_create(budget_bytes: u64) -> *mut SiftRsDistinctU64 {
    Box::into_raw(Box::new(SiftRsDistinctU64(DistinctU64Core::new(
        budget_bytes,
    ))))
}

/// Drops a `SiftRsDistinctU64`.
///
/// # Safety
/// `d` must be null or returned by `sift_rs_du64_create` and not yet dropped.
pub unsafe extern "C" fn sift_rs_du64_drop(d: *mut c_void) {
    if !d.is_null() {
        // SAFETY: `d` was allocated via `Box::into_raw`.
        unsafe { drop(Box::from_raw(d.cast::<SiftRsDistinctU64>())) };
    }
}

/// Adds `vals[..n]` to `d`, returning how many were accepted within budget.
///
/// # Safety
/// `d` must be valid; `vals` must hold `n` readable `u64`s when `n > 0`.
pub unsafe extern "C" fn sift_rs_du64_add(
    d: *mut SiftRsDistinctU64,
    vals: *const u64,
    n: u32,
) -> u32 {
    // SAFETY: caller passes valid `d` and `vals[..n]`.
    let (Some(set), s) = (unsafe { d.as_mut() }, unsafe { c_slice(vals, n as usize) }) else {
        return 0;
    };
    set.0.add_batch(s)
}

/// Returns distinct count (`sift_du64_count`).
///
/// # Safety
/// `d` must be a valid readable `SiftRsDistinctU64`.
pub unsafe extern "C" fn sift_rs_du64_count(d: *const SiftRsDistinctU64) -> u64 {
    // SAFETY: caller passes valid handle.
    unsafe { d.as_ref() }.map_or(0, |s| s.0.count())
}

/// Returns resident bytes (`sift_du64_bytes`).
///
/// # Safety
/// `d` must be a valid readable `SiftRsDistinctU64`.
pub unsafe extern "C" fn sift_rs_du64_bytes(d: *const SiftRsDistinctU64) -> u64 {
    // SAFETY: caller passes valid handle.
    unsafe { d.as_ref() }.map_or(0, |s| s.0.bytes())
}

/// Returns peak bytes after `more` distinct insertions (`sift_du64_bytes_after`).
///
/// # Safety
/// `d` must be a valid readable `SiftRsDistinctU64`.
pub unsafe extern "C" fn sift_rs_du64_bytes_after(d: *const SiftRsDistinctU64, more: u32) -> u64 {
    // SAFETY: caller passes valid handle.
    unsafe { d.as_ref() }.map_or(0, |s| s.0.bytes_after(more))
}

/// Cursor iteration for `sift_du64_each` (start with `*cursor = 0`).
///
/// # Safety
/// `d`, `cursor`, and `val_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_du64_iter_next(
    d: *const SiftRsDistinctU64,
    cursor: *mut u64,
    val_out: *mut u64,
) -> bool {
    // SAFETY: caller passes valid pointers.
    let (Some(set), Some(cur), Some(out)) =
        (unsafe { d.as_ref() }, unsafe { cursor.as_mut() }, unsafe {
            val_out.as_mut()
        })
    else {
        return false;
    };
    if let Some(v) = set.0.iter_next(cur) {
        *out = v;
        true
    } else {
        false
    }
}
