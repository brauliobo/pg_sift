//! Live C-ABI FFI exports replacing pure bitmap and bisection helpers in:
//! - `src/col/f2/derived/dirty_plan.c` (`sift_derived_range_has_dirty`, `sift_derived_range_count_dirty`)
//! - `src/col/f2/derived/dirty_plan_split.c` (`sift_derived_split_bisect`)
//!
//! Backed by `#![forbid(unsafe_code)]` `sift-f2-derived::dir_codec` and
//! ABI-verified `SiftPreaggSplitOut` / `SiftDerivedPartPlan`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_f2_derived::dir_codec::{dirty_range_bisect_mid, range_count_dirty, range_has_dirty};

use crate::f2_derived_compact_ffi::{host_alloc_bytes, host_free_ptr};
use crate::guard::{opt_slice, opt_slice_mut};

use super::derived_abi::{SiftDerivedPartPlan, SiftPreaggSplitOut};

/// C-ABI mirror of `SiftPreaggDirtyRange` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggDirtyRange {
    pub part_idx: c_int,
    pub first: u32,
    pub end: u32,
    pub prior_idx: c_int,
}

const _: () = assert!(size_of::<SiftPreaggDirtyRange>() == 16);

#[inline]
unsafe fn bit_words<'a>(bits: *const u64, end_gran: u32) -> Option<&'a [u64]> {
    if bits.is_null() {
        return None;
    }
    let nwords = (end_gran as usize).div_ceil(64);
    // SAFETY: caller guarantees `bits` covers `[0, end_gran)`.
    Some(unsafe { opt_slice(bits, nwords) })
}

/// Returns true iff any granule in `[start, start + span)` has its dirty bit set.
///
/// # Safety
/// `bits` must be null or cover `[start, start + span)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_range_has_dirty(
    bits: *const u64,
    start: u32,
    span: u32,
) -> bool {
    let end = start.saturating_add(span);
    // SAFETY: `bits` covers `[start, end)` per caller contract.
    let words = unsafe { bit_words(bits, end) };
    range_has_dirty(words, start, span)
}

unsafe fn push_dirty_range(split: &mut SiftPreaggSplitOut, item: SiftPreaggDirtyRange) {
    if split.ndirty == split.dirty_cap {
        let next = if split.dirty_cap == 0 {
            16
        } else {
            split.dirty_cap * 2
        };
        // SAFETY: active PG memory context; copying old elements and freeing old buffer.
        let dst = unsafe {
            let p = host_alloc_bytes((next as usize) * size_of::<SiftPreaggDirtyRange>(), false)
                .cast::<SiftPreaggDirtyRange>();
            if !split.dirty.is_null() && split.ndirty > 0 {
                ptr::copy_nonoverlapping(split.dirty, p, split.ndirty as usize);
                host_free_ptr(split.dirty.cast::<c_void>());
            }
            p
        };
        split.dirty = dst;
        split.dirty_cap = next;
    }
    let idx = split.ndirty as usize;
    // SAFETY: `idx < split.dirty_cap`.
    unsafe { *split.dirty.add(idx) = item };
    split.ndirty += 1;
}

/// Repeatedly bisects the dirtiest range in `split` until `split->ndirty >= target_ranges`.
///
/// # Safety
/// `split` must be a valid writable `SiftPreaggSplitOut`; `parts` null or valid array.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_split_bisect(
    split: *mut SiftPreaggSplitOut,
    parts: *const SiftDerivedPartPlan,
    target_ranges: c_int,
) {
    // SAFETY: `split` is valid and writable per caller contract.
    let Some(sp) = (unsafe { split.as_mut() }) else {
        return;
    };
    while sp.ndirty < target_ranges {
        let nd = sp.ndirty.max(0) as usize;
        // SAFETY: `sp.dirty` covers `nd` valid entries.
        let ranges = unsafe { opt_slice_mut(sp.dirty, nd) };
        let mut best: Option<(usize, u32)> = None;
        for (i, r) in ranges.iter().enumerate() {
            let bits_ptr = if parts.is_null() || r.part_idx < 0 {
                ptr::null()
            } else {
                // SAFETY: `r.part_idx` indexes `parts` per caller contract.
                unsafe { (*parts.add(r.part_idx as usize)).dirty_bits.cast_const() }
            };
            let span = r.end.saturating_sub(r.first);
            // SAFETY: `bits_ptr` covers `[r.first, r.end)` when non-null.
            let words = unsafe { bit_words(bits_ptr, r.end) };
            let dirty = range_count_dirty(words, r.first, span);
            let best_dirty = best.map_or(1, |(_, d)| d);
            if dirty > best_dirty {
                best = Some((i, dirty));
            }
        }
        let Some((best_idx, best_dirty)) = best else {
            break;
        };
        let orig = ranges[best_idx];
        let bits_ptr = if parts.is_null() || orig.part_idx < 0 {
            ptr::null()
        } else {
            // SAFETY: `orig.part_idx` indexes `parts` per caller contract.
            unsafe { (*parts.add(orig.part_idx as usize)).dirty_bits.cast_const() }
        };
        // SAFETY: `bits_ptr` covers `[orig.first, orig.end)` when non-null.
        let words = unsafe { bit_words(bits_ptr, orig.end) };
        let mid = dirty_range_bisect_mid(words, orig.first, orig.end, best_dirty);
        ranges[best_idx].end = mid;
        // SAFETY: pushes second half onto `sp.dirty`.
        unsafe {
            push_dirty_range(
                sp,
                SiftPreaggDirtyRange {
                    part_idx: orig.part_idx,
                    first: mid,
                    end: orig.end,
                    prior_idx: orig.prior_idx,
                },
            );
        }
    }
}
