use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::{host_alloc_bytes, host_free_ptr};
use crate::preagg::derived::abi::{SiftDerivedPartPlan, SiftPreaggSplitOut};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_f2_derived::dir_codec::{dirty_range_bisect_mid, range_count_dirty, range_has_dirty};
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
    Some(unsafe { opt_slice(bits, nwords) })
}
pub unsafe fn sift_derived_range_has_dirty(bits: *const u64, start: u32, span: u32) -> bool {
    let end = start.saturating_add(span);
    let words = unsafe { bit_words(bits, end) };
    range_has_dirty(words, start, span)
}
fn push_dirty_range(split: &mut SiftPreaggSplitOut, item: SiftPreaggDirtyRange) {
    unsafe {
        if split.ndirty == split.dirty_cap {
            let next = if split.dirty_cap == 0 {
                16
            } else {
                split.dirty_cap * 2
            };
            let dst = {
                let p =
                    host_alloc_bytes((next as usize) * size_of::<SiftPreaggDirtyRange>(), false)
                        .cast::<SiftPreaggDirtyRange>();
                if !split.dirty.is_null() && split.ndirty > 0 {
                    ptr::copy_nonoverlapping(split.dirty, p, split.ndirty as usize);
                    host_free_ptr(split.dirty);
                }
                p
            };
            split.dirty = dst;
            split.dirty_cap = next;
        }
        let idx = split.ndirty as usize;
        *split.dirty.add(idx) = item;
        split.ndirty += 1;
    }
}
pub(crate) unsafe fn sift_derived_split_bisect(
    split: *mut SiftPreaggSplitOut,
    parts: *const SiftDerivedPartPlan,
    target_ranges: c_int,
) {
    unsafe {
        let Some(sp) = split.as_mut() else {
            return;
        };
        while sp.ndirty < target_ranges {
            let nd = sp.ndirty.max(0) as usize;
            let ranges = opt_slice_mut(sp.dirty, nd);
            let mut best: Option<(usize, u32)> = None;
            for (i, r) in ranges.iter().enumerate() {
                let bits_ptr = if parts.is_null() || r.part_idx < 0 {
                    ptr::null()
                } else {
                    (*parts.add(r.part_idx as usize)).dirty_bits.cast_const()
                };
                let span = r.end.saturating_sub(r.first);
                let words = bit_words(bits_ptr, r.end);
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
                (*parts.add(orig.part_idx as usize)).dirty_bits.cast_const()
            };
            let words = bit_words(bits_ptr, orig.end);
            let mid = dirty_range_bisect_mid(words, orig.first, orig.end, best_dirty);
            ranges[best_idx].end = mid;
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
