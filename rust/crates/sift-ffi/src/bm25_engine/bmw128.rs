//! C-ABI FFI exports for BMW128 block-max upper-bound scanning (`src/bm25/posting/bmw128.c`)
//! backed by `sift_simd::bm25::bmw128_ub`, plus `live2` `BND2` checksum and bound clamping
//! (`sift_bm25::segment::live`).

#[cfg(not(feature = "sb-shift-3"))]
use core::ptr;
use core::slice;

#[cfg(not(feature = "sb-shift-3"))]
use sift_bm25::segment::live::{Live2BoundEntry, apply_live_bounds, live2_bounds_checksum};
use sift_bm25::varint::fnv1a_32;
use sift_simd::bm25::{Bmw128, bmw128_ub};

use crate::bm25_engine::SiftBmw128;

const _: () = {
    assert!(core::mem::size_of::<SiftBmw128>() == core::mem::size_of::<Bmw128>());
    assert!(core::mem::align_of::<SiftBmw128>() == core::mem::align_of::<Bmw128>());
};

/// No-op hook: `sift_simd::bm25::bmw128_ub` reads the shared CPU dispatch snapshot directly.
pub fn rebind_bmw128_simd() {}

/// Registers BMW128 SIMD dispatch (called from `_PG_init` / `sift_post_init`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_post_init() {}

/// SIMD upper-bound reduction over `n` 128-doc BMW headers (`sift_post_bmw128_ub_scan`).
///
/// # Safety
/// When `n > 0`, `arr` must point to at least `n` valid `SiftBmw128` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_post_bmw128_ub_scan(
    arr: *const SiftBmw128,
    n: u32,
    k1_1mb: f32,
    k1_b_inv: f32,
    w_scale: f32,
) -> f32 {
    if n == 0 || arr.is_null() {
        return 0.0f32;
    }
    // SAFETY: `SiftBmw128` and `Bmw128` are layout-identical `#[repr(C)]` 4-byte structs,
    // and caller guarantees `arr` holds `n` readable entries.
    let slice = unsafe { slice::from_raw_parts(arr.cast::<Bmw128>(), n as usize) };
    bmw128_ub(slice, k1_1mb, k1_b_inv, w_scale)
}

// ============================================================================
// BND2 live-bounds helpers (`sift-bm25::segment::live`)
// ============================================================================

#[cfg(feature = "sb-shift-3")]
const LIVE2_BLKS_PER_SB: usize = 1;
#[cfg(not(feature = "sb-shift-3"))]
const LIVE2_BLKS_PER_SB: usize = 16;

/// C-ABI mirror of `SiftLive2BoundEntry` in `src/core/f1/page.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftLive2BoundEntryC {
    pub post_off: u64,
    pub sb: u32,
    pub pad: u32,
    pub blk: [u8; LIVE2_BLKS_PER_SB],
}

/// FNV-1a 32-bit checksum over `SiftLive2BoundEntry[0..nentries]` (`sift_live2_bounds_checksum`).
///
/// # Safety
/// When `nentries > 0`, `entries` must point to `nentries` valid `SiftLive2BoundEntryC` items.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live2_bounds_checksum(
    entries: *const SiftLive2BoundEntryC,
    nentries: u32,
) -> u32 {
    if nentries == 0 || entries.is_null() {
        return fnv1a_32(&[]);
    }
    let n = nentries as usize;
    #[cfg(not(feature = "sb-shift-3"))]
    {
        // SAFETY: caller guarantees `entries` has `n` valid 32-byte `SiftLive2BoundEntryC` values.
        let slice = unsafe { slice::from_raw_parts(entries, n) };
        let mut owned = Vec::with_capacity(n);
        for e in slice {
            owned.push(Live2BoundEntry {
                post_off: e.post_off,
                sb: e.sb,
                pad: e.pad,
                blk: e.blk,
            });
        }
        live2_bounds_checksum(&owned)
    }
    #[cfg(feature = "sb-shift-3")]
    {
        let nbytes = n * core::mem::size_of::<SiftLive2BoundEntryC>();
        // SAFETY: caller guarantees `entries` is valid for `nbytes` readable bytes.
        let bytes = unsafe { slice::from_raw_parts(entries.cast::<u8>(), nbytes) };
        fnv1a_32(bytes)
    }
}

/// Binary-searches sorted `BND2` entries for `(post_off, sb)` and clamps `disk[b]` into `out[b]`.
///
/// # Safety
/// `entries` must point to `nentries` valid sorted entries; `disk` and `out` must point to
/// `LIVE2_BLKS_PER_SB` bytes.
pub unsafe extern "C" fn sift_rs_live2_apply_bounds(
    entries: *const SiftLive2BoundEntryC,
    nentries: u32,
    post_off: u64,
    sb: u32,
    disk: *const u8,
    out: *mut u8,
) -> bool {
    if nentries == 0 || entries.is_null() || disk.is_null() || out.is_null() {
        return false;
    }
    let n = nentries as usize;
    // SAFETY: caller guarantees `entries` points to `n` valid items.
    let slice = unsafe { slice::from_raw_parts(entries, n) };
    let Ok(idx) = slice.binary_search_by(|e| e.post_off.cmp(&post_off).then_with(|| e.sb.cmp(&sb)))
    else {
        return false;
    };
    #[cfg(not(feature = "sb-shift-3"))]
    {
        let ent = Live2BoundEntry {
            post_off: slice[idx].post_off,
            sb: slice[idx].sb,
            pad: slice[idx].pad,
            blk: slice[idx].blk,
        };
        let mut disk_arr = [0u8; 16];
        // SAFETY: caller guarantees `disk` holds 16 readable bytes.
        unsafe { ptr::copy_nonoverlapping(disk, disk_arr.as_mut_ptr(), 16) };
        let Some(clamped) = apply_live_bounds(&[ent], post_off, sb, &disk_arr) else {
            return false;
        };
        // SAFETY: caller guarantees `out` holds 16 writable bytes.
        unsafe { ptr::copy_nonoverlapping(clamped.as_ptr(), out, 16) };
        true
    }
    #[cfg(feature = "sb-shift-3")]
    {
        // SAFETY: caller guarantees `disk` and `out` point to `LIVE2_BLKS_PER_SB` bytes.
        unsafe {
            for b in 0..LIVE2_BLKS_PER_SB {
                *out.add(b) = (*disk.add(b)).min(slice[idx].blk[b]);
            }
        }
        true
    }
}
