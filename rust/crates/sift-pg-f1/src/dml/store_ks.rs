//! C-ABI FFI helpers for Format 1 core storage (`dirchain`, `freelist`).

use core::mem::{offset_of, size_of};
use core::slice;

use sift_f1_store::dir_substrate::wire::SIFT_BOUND_BYTES;

use crate::dml::common::host_alloc_in;

/// C-ABI `SiftChainRef` matching `src/core/f1/page.h` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CSiftChainRef {
    pub blk: u32,
    pub n: u16,
    pub at: u16,
    pub generation: u64,
    pub lineage: u64,
    pub lo: [u8; SIFT_BOUND_BYTES],
}
const _: () = assert!(size_of::<CSiftChainRef>() == 64);
const _: () = assert!(offset_of!(CSiftChainRef, blk) == 0);
const _: () = assert!(offset_of!(CSiftChainRef, n) == 4);
const _: () = assert!(offset_of!(CSiftChainRef, generation) == 8);
const _: () = assert!(offset_of!(CSiftChainRef, lineage) == 16);
const _: () = assert!(offset_of!(CSiftChainRef, lo) == 24);

/// C-ABI `SiftDirPart` matching `src/core/f1/dirchain/dirchain.h` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDirPart {
    pub lineage: u64,
    pub first: u32,
    pub n: u32,
    pub lo: [u8; SIFT_BOUND_BYTES],
}

const _: () = assert!(size_of::<CSiftDirPart>() == 56);
const _: () = assert!(offset_of!(CSiftDirPart, lineage) == 0);
const _: () = assert!(offset_of!(CSiftDirPart, first) == 8);
const _: () = assert!(offset_of!(CSiftDirPart, n) == 12);
const _: () = assert!(offset_of!(CSiftDirPart, lo) == 16);

/// C-ABI `SiftFreeExtent` matching `src/core/f1/page.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftFreeExtent {
    pub start: u32,
    pub nblocks: u32,
    pub safexid: u64,
}

const _: () = assert!(size_of::<CSiftFreeExtent>() == 16);

/// Extracts directory partition descriptors from `leaves[0..nleaves]` into a host-allocated
/// `CSiftDirPart` array (`sift_dirchain_parts` backend).
///
/// # Safety
/// `leaves` must be readable for `nleaves` elements when `nleaves > 0`; `out_parts` must be a
/// valid writable pointer.
pub unsafe fn sift_rs_f1_dirchain_parts(
    leaves: *const CSiftChainRef,
    nleaves: u32,
    out_parts: *mut *mut CSiftDirPart,
) -> i32 {
    if out_parts.is_null() {
        return 0;
    }
    let mut parts = Vec::new();
    if nleaves > 0 && !leaves.is_null() {
        // SAFETY: caller guarantees `leaves` points to `nleaves` readable entries.
        let slice = unsafe { slice::from_raw_parts(leaves, nleaves as usize) };
        let mut first = 0u32;
        for r in slice {
            let count = u32::from(r.n);
            if r.lineage != 0 {
                parts.push(CSiftDirPart {
                    lineage: r.lineage,
                    first,
                    n: count,
                    lo: r.lo,
                });
            }
            first = first.saturating_add(count);
        }
    }
    let alloc_count = parts.len().max(1);
    let bytes = alloc_count * size_of::<CSiftDirPart>();
    // SAFETY: allocates in current host MemoryContext via `SIFT_HOST_TRY` (always non-null so C `pfree` is safe).
    let dst = unsafe { host_alloc_in(core::ptr::null_mut(), bytes, false) }.cast::<CSiftDirPart>();
    if dst.is_null() {
        // SAFETY: `out_parts` is valid.
        unsafe { *out_parts = core::ptr::null_mut() };
        return 0;
    }
    if !parts.is_empty() {
        // SAFETY: `dst` has room for `parts.len()` elements.
        unsafe { core::ptr::copy_nonoverlapping(parts.as_ptr(), dst, parts.len()) };
    }
    // SAFETY: `out_parts` is valid.
    unsafe { *out_parts = dst };
    parts.len() as i32
}
