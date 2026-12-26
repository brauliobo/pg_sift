//! C-ABI FFI exports for keyed unit address lookup (`src/col/f1/enc/enc.h`),
//! replacing `src/col/f1/unit_find.c`.

use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::unit_find::{
    FIND_ROWS_BISECT, fill_addr_idx_first, gallop_lower_bound, match_page_hits,
};
use sift_host::SiftError;

use crate::am_table_ffi::host_helpers::host_alloc;
use crate::ffi_guard;
use crate::f1::core::unit::{keyed_load_inner, keyed_page_offsets_inner, page_offsets_all_inner};
use crate::f1::core::{SiftAddrIdxC, SiftCUnitViewC};

const FIND_DENSE_KEYS: u64 = 3;
const FIND_PAGES_ONE_BY_ONE: u32 = 3;
const SIFT_ADDR_IDX_SPAN: u64 = 8;

#[inline]
fn u64_from(keys: &[u64], lo: usize, want: u64) -> usize {
    gallop_lower_bound(keys, lo, want)
}

#[inline]
fn page_from_block(blocks: &[u32], lo: usize, blk: u32) -> usize {
    gallop_lower_bound(blocks, lo, blk)
}

pub(crate) unsafe fn find_keyed_inner(
    v: *mut SiftCUnitViewC,
    keys: &[u64],
    rows: &mut [u32],
    at: &mut [u64],
) -> Result<u32, SiftError> {
    // SAFETY: caller guarantees `v` is valid and `kbody` is loaded.
    unsafe { keyed_load_inner(v)? };
    // SAFETY: `v` is valid and `blocks`/`rowstart` are populated.
    let vr = unsafe { &*v };
    let npages = vr.npages as usize;
    if npages == 0 || keys.is_empty() {
        return Ok(0);
    }
    // SAFETY: `blocks` has `npages` entries; `rowstart` has `npages + 1` entries.
    let blocks = unsafe { slice::from_raw_parts(vr.blocks, npages) };
    // SAFETY: `rowstart` has `npages + 1` entries.
    let rowstart = unsafe { slice::from_raw_parts(vr.rowstart, npages + 1) };

    let dense =
        (keys.len() as u64) >= FIND_DENSE_KEYS * (u64::from(vr.kblk1) - u64::from(vr.kblk0) + 1);
    let mut p = 0usize;
    let mut k = 0usize;
    let mut found = 0usize;
    let mut decoded = 0u32;

    while k < keys.len() && p < npages {
        let blk = (keys[k] >> 16) as u32;
        if blocks[p] < blk {
            p = page_from_block(blocks, p + 1, blk);
            continue;
        }
        if blocks[p] > blk {
            k = u64_from(keys, k + 1, u64::from(blocks[p]) << 16);
            continue;
        }
        decoded += 1;
        if decoded == FIND_PAGES_ONE_BY_ONE {
            // SAFETY: `v` is valid.
            unsafe { page_offsets_all_inner(v)? };
        }
        let r0 = rowstart[p] as usize;
        let r1 = rowstart[p + 1] as usize;
        // SAFETY: `v` is valid and `p < npages`.
        let ko = unsafe { keyed_page_offsets_inner(v, p as u32)? };
        if dense
            && k + (r1 - r0) * FIND_ROWS_BISECT < keys.len()
            && ((keys[k + (r1 - r0) * FIND_ROWS_BISECT] >> 16) as u32) == blk
        {
            let kend = u64_from(
                keys,
                k + (r1 - r0) * FIND_ROWS_BISECT,
                (u64::from(blk) + 1) << 16,
            );
            found = match_page_hits(keys, (k, kend), blk, ko, (r0, r1), rows, at, found);
            k = kend;
        } else {
            let mut r = r0;
            while k < keys.len() && ((keys[k] >> 16) as u32) == blk {
                let off = (keys[k] & 0xFFFF) as u16;
                while r < r1 && ko[r - r0] < off {
                    r += 1;
                }
                if r < r1 && ko[r - r0] == off {
                    rows[found] = r as u32;
                    at[found] = keys[k];
                    found += 1;
                }
                k += 1;
            }
        }
        p += 1;
    }
    Ok(found as u32)
}

/// Builds a block-indexed address table in `CurrentMemoryContext` (`sift_addr_idx_make`).
///
/// # Safety
/// `keys` must be readable for `n` ascending `u64` entries when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_addr_idx_make(keys: *const u64, n: u32) -> *mut SiftAddrIdxC {
    if n == 0 || keys.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `keys` has `n` readable entries.
    let kslice = unsafe { slice::from_raw_parts(keys, n as usize) };
    let blk0 = (kslice[0] >> 16) as u32;
    let blk1 = (kslice[kslice.len() - 1] >> 16) as u32;
    let span = u64::from(blk1) - u64::from(blk0) + 1;
    if span > SIFT_ADDR_IDX_SPAN * u64::from(n) {
        return ptr::null_mut();
    }
    // SAFETY: allocates `SiftAddrIdxC` in `CurrentMemoryContext`.
    let x = unsafe { host_alloc(ptr::null_mut(), size_of::<SiftAddrIdxC>(), 8, false) }
        .cast::<SiftAddrIdxC>();
    if x.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: allocates `first[span + 1]` in `CurrentMemoryContext`.
    let first_ptr = unsafe {
        host_alloc(
            ptr::null_mut(),
            ((span as usize) + 1) * size_of::<u32>(),
            4,
            false,
        )
    }
    .cast::<u32>();
    if first_ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `first_ptr` has `span + 1` writable u32s.
    let first = unsafe { slice::from_raw_parts_mut(first_ptr, (span as usize) + 1) };
    fill_addr_idx_first(kslice, blk0, first);
    // SAFETY: `x` is valid and writable.
    unsafe {
        *x = SiftAddrIdxC {
            keys,
            n,
            blk0,
            blk1,
            first: first_ptr,
        };
    }
    x
}

/// Rust backend for `sift_cunit_find_addrs` (zero `longjmp` through Rust frames).
///
/// # Safety
/// `v` and `idx` must be valid with `kbody` present; `rows` and `at` must hold `idx.n` elements;
/// `found_out` must be writable; `err` must be null or writable.
pub unsafe extern "C" fn sift_rs_cunit_find_addrs(
    v: *const SiftCUnitViewC,
    idx: *const SiftAddrIdxC,
    rows: *mut u32,
    at: *mut u64,
    found_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if v.is_null() || idx.is_null() || found_out.is_null() {
            return Ok(());
        }
        // SAFETY: caller guarantees `idx` is valid.
        let ir = unsafe { &*idx };
        if ir.n == 0 || ir.keys.is_null() || ir.first.is_null() || rows.is_null() || at.is_null() {
            // SAFETY: `found_out` is writable.
            unsafe { *found_out = 0 };
            return Ok(());
        }
        // SAFETY: `v` is valid.
        unsafe { keyed_load_inner(v.cast_mut())? };
        // SAFETY: `v` is valid and `blocks`/`rowstart` are populated.
        let vr = unsafe { &*v };
        let npages = vr.npages as usize;
        if npages == 0 {
            // SAFETY: `found_out` is writable.
            unsafe { *found_out = 0 };
            return Ok(());
        }
        // SAFETY: `blocks` holds `npages` entries; `rowstart` holds `npages + 1`.
        let blocks = unsafe { slice::from_raw_parts(vr.blocks, npages) };
        // SAFETY: `rowstart` holds `npages + 1` entries.
        let rowstart = unsafe { slice::from_raw_parts(vr.rowstart, npages + 1) };
        // SAFETY: `ir.keys` holds `ir.n` entries; `rows`/`at` hold `ir.n` writable entries.
        let keys = unsafe { slice::from_raw_parts(ir.keys, ir.n as usize) };
        // SAFETY: `rows` holds `ir.n` writable entries.
        let rslice = unsafe { slice::from_raw_parts_mut(rows, ir.n as usize) };
        // SAFETY: `at` holds `ir.n` writable entries.
        let aslice = unsafe { slice::from_raw_parts_mut(at, ir.n as usize) };
        let span = (u64::from(ir.blk1) - u64::from(ir.blk0) + 1) as usize;
        // SAFETY: `ir.first` holds `span + 1` entries.
        let first = unsafe { slice::from_raw_parts(ir.first, span + 1) };

        let mut found = 0usize;
        let mut decoded = 0u32;
        let mut p = page_from_block(blocks, 0, ir.blk0);
        while p < npages && blocks[p] <= ir.blk1 {
            let blk = blocks[p];
            let bi = (blk - ir.blk0) as usize;
            let ks = first[bi] as usize;
            let ke = first[bi + 1] as usize;
            if ks != ke {
                decoded += 1;
                if decoded == FIND_PAGES_ONE_BY_ONE {
                    // SAFETY: `v` is valid.
                    unsafe { page_offsets_all_inner(v.cast_mut())? };
                }
                // SAFETY: `v` is valid and `p < npages`.
                let ko = unsafe { keyed_page_offsets_inner(v.cast_mut(), p as u32)? };
                found = match_page_hits(
                    keys,
                    (ks, ke),
                    blk,
                    ko,
                    (rowstart[p] as usize, rowstart[p + 1] as usize),
                    rslice,
                    aslice,
                    found,
                );
            }
            p += 1;
        }
        // SAFETY: `found_out` is writable.
        unsafe { *found_out = found as u32 };
        Ok(())
    })
}
