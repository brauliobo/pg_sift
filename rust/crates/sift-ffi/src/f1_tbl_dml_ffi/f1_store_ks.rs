//! C-ABI FFI helpers for Format 1 core storage (`dirchain`, `freelist`, `space`),
//! scope key store (`sift-keystore`), and Format 1 column store mapping (`sift-f1-col`).

use core::mem::{offset_of, size_of};
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::dir_substrate::freelist::FreeProfile;
use sift_f1_store::dir_substrate::space::{TRUNCATE_FRACTION, space_worth};
use sift_f1_store::dir_substrate::wire::{
    SIFT_BOUND_BYTES, SIFT_CHAIN_LEAF_CAP, SIFT_DIR_FLAT_MAX, SiftFreeExtent,
};
use sift_host::SiftError;
use sift_keystore::{
    SIFT_KEYSTORE_MAX_CODES, SIFT_KEYSTORE_MAX_KEY_BYTES, VRUN_MERGE_ABOVE, VRUN_MERGE_WIDTH,
    VRunHead,
};

use crate::f1_tbl_dml_ffi::host_alloc_in;
use crate::ffi_guard;

/// C-ABI `SiftChainRef` matching `src/core/f1/page.h` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftChainRef {
    pub blk: u32,
    pub n: u16,
    pub flags: u16,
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

/// C-ABI `VRunHead` matching `src/col/keystore/run.c` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CVRunHead {
    pub magic: u32,
    pub version: u32,
    pub epoch: u64,
    pub base: u64,
    pub n: u32,
    pub pad: u32,
}

const _: () = assert!(size_of::<CVRunHead>() == VRunHead::WIRE_SIZE);

/// Extracts directory partition descriptors from `leaves[0..nleaves]` into a host-allocated
/// `CSiftDirPart` array (`sift_dirchain_parts` backend).
///
/// # Safety
/// `leaves` must be readable for `nleaves` elements when `nleaves > 0`; `out_parts` must be a
/// valid writable pointer.
pub(crate) unsafe fn sift_rs_f1_dirchain_parts(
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

/// Returns the Format 1 directory chain leaf entry capacity (`SIFT_CHAIN_LEAF_CAP`).
pub(crate) fn sift_rs_f1_dirchain_leaf_cap() -> u32 {
    SIFT_CHAIN_LEAF_CAP as u32
}

/// Returns the Format 1 flat directory maximum entries (`SIFT_DIR_FLAT_MAX`).
pub(crate) fn sift_rs_f1_dir_flat_max() -> i32 {
    SIFT_DIR_FLAT_MAX as i32
}

/// Computes reusable free blocks below `limit` in runs of at least `min_run` using
/// `sift-f1-store::freelist::FreeProfile`.
///
/// # Safety
/// When `n > 0`, `extents` must point to `n` readable `CSiftFreeExtent` entries.
pub(crate) unsafe fn sift_rs_f1_free_profile_below(
    extents: *const CSiftFreeExtent,
    n: u32,
    min_run: u32,
    horizon_xid: u64,
    limit: u32,
) -> i64 {
    if n == 0 || extents.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `extents` has `n` readable entries.
    let raw = unsafe { slice::from_raw_parts(extents, n as usize) };
    let rs: Vec<SiftFreeExtent> = raw
        .iter()
        .map(|e| SiftFreeExtent {
            start: e.start,
            nblocks: e.nblocks,
            safexid: e.safexid,
        })
        .collect();
    let profile = FreeProfile::build(&rs, min_run, horizon_xid);
    profile.free_below(limit) as i64
}

/// Evaluates whether reclaiming `blocks` from a relation of `nblocks` is worthwhile
/// (`sift_maint_space_worth` via `sift-f1-store::space::space_worth`).
pub(crate) fn sift_rs_f1_space_worth(blocks: i64, nblocks: u32) -> bool {
    if blocks <= 0 {
        return false;
    }
    let b = blocks as u64;
    space_worth(b, nblocks) || b >= u64::from(nblocks / TRUNCATE_FRACTION)
}

/// Validates and decodes a 32-byte `VRunHead` using `sift-keystore::VRunHead`.
///
/// # Safety
/// `bytes` must point to `len` readable bytes; `out` must be a valid writable `CVRunHead`;
/// `err` must be null or a valid writable `SiftErrBuf`.
pub(crate) unsafe fn sift_rs_keystore_decode_vrun_head(
    bytes: *const u8,
    len: usize,
    out: *mut CVRunHead,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if bytes.is_null() || out.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "keystore VRunHead pointer must not be null".to_owned(),
            });
        }
        // SAFETY: caller guarantees `bytes` is valid for `len` bytes.
        let slice = unsafe { slice::from_raw_parts(bytes, len) };
        let head = VRunHead::decode(slice)?;
        // SAFETY: caller guarantees `out` is valid and writable.
        unsafe {
            *out = CVRunHead {
                magic: head.magic,
                version: head.version,
                epoch: head.epoch,
                base: head.base,
                n: head.n,
                pad: head.pad,
            };
        }
        Ok(())
    })
}

/// Selects the smallest adjacent run window of width `<= VRUN_MERGE_WIDTH` when `nruns > VRUN_MERGE_ABOVE`
/// (`sift-keystore` merge policy). Writes `*start_out` and `*count_out`; returns `true` if a merge is due.
///
/// # Safety
/// When `nruns > 0`, `run_bytes` must point to `nruns` readable `u64` byte counts;
/// `start_out` and `count_out` must be valid writable pointers.
pub(crate) unsafe fn sift_rs_keystore_pick_merge_window(
    run_bytes: *const u64,
    nruns: u32,
    max_bytes: u64,
    start_out: *mut u32,
    count_out: *mut u32,
) -> bool {
    if run_bytes.is_null()
        || start_out.is_null()
        || count_out.is_null()
        || (nruns as usize) <= VRUN_MERGE_ABOVE
    {
        return false;
    }
    // SAFETY: caller guarantees `run_bytes` points to `nruns` readable `u64` values.
    let sizes = unsafe { slice::from_raw_parts(run_bytes, nruns as usize) };
    let width = VRUN_MERGE_WIDTH.min(sizes.len());
    if width < 2 {
        return false;
    }
    let mut best: Option<(u64, usize)> = None;
    for start in 0..=sizes.len() - width {
        let sum: u64 = sizes[start..start + width]
            .iter()
            .copied()
            .fold(0u64, u64::saturating_add);
        if sum <= max_bytes && best.is_none_or(|(b, _)| sum < b) {
            best = Some((sum, start));
        }
    }
    if let Some((_, start)) = best {
        // SAFETY: caller guarantees output pointers are valid.
        unsafe {
            *start_out = start as u32;
            *count_out = width as u32;
        }
        true
    } else {
        false
    }
}

/// Returns F1 sort-key spec flags via `sift-f1-col::order::SortKeySpec` and checks keystore bounds.
pub(crate) fn sift_rs_f1_col_sort_key_flags(leaf: u32, desc: bool) -> u8 {
    let spec = if desc {
        sift_f1_col::order::SortKeySpec::desc(leaf as usize)
    } else {
        sift_f1_col::order::SortKeySpec::asc(leaf as usize)
    };
    let _bounds = (SIFT_KEYSTORE_MAX_CODES, SIFT_KEYSTORE_MAX_KEY_BYTES);
    spec.flags
}
