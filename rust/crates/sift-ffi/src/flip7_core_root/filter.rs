//! Thin C-ABI shim for portable TIDBitmap superblock/offset mask filter (`sift_col_am::filter`).

use core::mem::{align_of, size_of};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_col_am::filter::{
    copy_page_offmask, filter_extract_block, filter_sb_has_tid, set_tbm_offsets,
};

use crate::guard::{opt_slice, opt_slice_mut};

use super::{
    SIFT_BLK_PAGES, SIFT_OFFMASK_WORDS, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SB_SHIFT,
    host_alloc_in, host_grow_copy,
};

const FILTER_INIT_CAP: i64 = 64;

/// Per-superblock page and lossy bitmasks (`src/core/filter.h` `SiftFilterSB`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftFilterSB {
    pub sb: u32,
    pub row: u32,
    pub pages: [u64; SIFT_PAGEMASK_WORDS],
    pub lossy: [u64; SIFT_PAGEMASK_WORDS],
}

/// Superblock/offset mask filter (`src/core/filter.h` `SiftFilter`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftFilter {
    pub sb: *mut SiftFilterSB,
    pub nsb: i64,
    pub row: *mut [u64; SIFT_OFFMASK_WORDS],
    pub nrow: i64,
    pub exact_pages: i64,
    pub lossy_pages: i64,
    pub tuples: i64,
    pub mcxt: *mut HostMemCtx,
    pub capsb: i64,
    pub caprow: i64,
}

#[inline]
const fn block_sb(blk: u32) -> u32 {
    blk >> SIFT_SB_SHIFT
}

#[inline]
const fn key_block(key: u64) -> u32 {
    (key >> 16) as u32
}

/// Grows a C-allocated array in `mcxt` via `host_grow_copy`, updating `*ptr` on success.
///
/// # Safety
/// `mcxt` must be a valid host memory context and `*ptr` must hold `len` initialized elements.
pub(crate) unsafe fn grow_c_array<T>(
    mcxt: *mut sift_abi::HostMemCtx,
    ptr: &mut *mut T,
    len: usize,
    new_cap: usize,
) -> bool {
    let old_bytes = if ptr.is_null() {
        0
    } else {
        len * size_of::<T>()
    };
    let new_bytes = new_cap * size_of::<T>();
    // SAFETY: reallocates array inside `mcxt` without longjmp.
    let grown =
        unsafe { host_grow_copy(mcxt, (*ptr).cast(), old_bytes, new_bytes, align_of::<T>()) }
            .cast::<T>();
    if grown.is_null() {
        return false;
    }
    *ptr = grown;
    true
}

/// Allocates `count` items of type `T` inside `mcxt` via `host_alloc_in`.
///
/// # Safety
/// `mcxt` must be null or a valid host `MemoryContext`.
#[inline]
pub(crate) unsafe fn host_alloc_typed<T>(
    mcxt: *mut sift_abi::HostMemCtx,
    count: usize,
    zero: bool,
) -> *mut T {
    // SAFETY: delegates to `host_alloc_in` with type-derived size and alignment.
    unsafe { host_alloc_in(mcxt, count * size_of::<T>(), align_of::<T>(), zero) }.cast::<T>()
}

unsafe fn append_slot<'a, T>(
    mcxt: *mut HostMemCtx,
    ptr: &'a mut *mut T,
    len: &mut i64,
    cap: &mut i64,
    val: T,
) -> Option<&'a mut T> {
    if *len == *cap {
        let new_cap = cap.saturating_mul(2).max(FILTER_INIT_CAP);
        // SAFETY: reallocates array inside `mcxt` without longjmp.
        if !unsafe { grow_c_array(mcxt, ptr, *len as usize, new_cap as usize) } {
            return None;
        }
        *cap = new_cap;
    }
    let idx = *len as usize;
    *len += 1;
    // SAFETY: `idx < *cap` and `*ptr` has room for `*cap` elements.
    let slot = unsafe { &mut *ptr.add(idx) };
    *slot = val;
    Some(slot)
}

unsafe fn open_sb(f: &mut SiftFilter, sb: u32) -> Option<&mut SiftFilterSB> {
    if f.nsb > 0 {
        // SAFETY: `f.sb` holds at least `f.nsb` elements.
        let last = unsafe { &mut *f.sb.add((f.nsb - 1) as usize) };
        if last.sb == sb {
            return Some(last);
        }
    }
    let init = SiftFilterSB {
        sb,
        row: f.nrow as u32,
        pages: [0; SIFT_PAGEMASK_WORDS],
        lossy: [0; SIFT_PAGEMASK_WORDS],
    };
    // SAFETY: appends to `f.sb` inside `f.mcxt`.
    unsafe { append_slot(f.mcxt, &mut f.sb, &mut f.nsb, &mut f.capsb, init) }
}

unsafe fn new_row(f: &mut SiftFilter) -> Option<&mut [u64; SIFT_OFFMASK_WORDS]> {
    // SAFETY: appends a zeroed offset-mask row to `f.row` inside `f.mcxt`.
    unsafe {
        append_slot(
            f.mcxt,
            &mut f.row,
            &mut f.nrow,
            &mut f.caprow,
            [0; SIFT_OFFMASK_WORDS],
        )
    }
}

/// Allocates and initializes an empty `SiftFilter` in `mcxt`.
///
/// # Safety
/// `mcxt` must be null or a valid host `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_filter_create(mcxt: *mut HostMemCtx) -> *mut SiftFilter {
    // SAFETY: allocates `SiftFilter` and initial buffers in `mcxt`.
    unsafe {
        let f_ptr = host_alloc_typed::<SiftFilter>(mcxt, 1, true);
        let Some(f) = f_ptr.as_mut() else {
            return ptr::null_mut();
        };
        f.mcxt = mcxt;
        f.capsb = FILTER_INIT_CAP;
        f.caprow = FILTER_INIT_CAP;
        f.sb = host_alloc_typed::<SiftFilterSB>(mcxt, FILTER_INIT_CAP as usize, false);
        f.row =
            host_alloc_typed::<[u64; SIFT_OFFMASK_WORDS]>(mcxt, FILTER_INIT_CAP as usize, false);
        f_ptr
    }
}

/// Feeds one page yielded by `sift_tbm_next` into `f` during `sift_filter_build`.
///
/// # Safety
/// `f` must be a valid `SiftFilter`; when `!lossy && n > 0`, `offs` must point to `n`
/// readable 1-based heap offsets (`<= SIFT_OFFMASK_WORDS * 64`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_filter_add_tbm_page(
    f: *mut SiftFilter,
    blockno: u32,
    lossy_in: bool,
    offs: *const u16,
    n: i32,
    maxrows: i64,
) {
    // SAFETY: caller guarantees `f` is valid and `offs` holds `n` elements when `!lossy && n > 0`.
    let Some(filt) = (unsafe { f.as_mut() }) else {
        return;
    };
    let lossy = lossy_in || filt.nrow >= maxrows;
    if !lossy && n <= 0 {
        return;
    }
    let page = (blockno as usize) & (SIFT_SB_PAGES - 1);
    let bit = 1u64 << (page & 63);
    // SAFETY: `filt` is valid.
    let Some(fs) = (unsafe { open_sb(filt, block_sb(blockno)) }) else {
        return;
    };
    fs.pages[page / 64] |= bit;
    if lossy {
        fs.lossy[page / 64] |= bit;
        filt.lossy_pages += 1;
        return;
    }
    // SAFETY: `filt` is valid and `offs` holds `n` readable elements.
    let (Some(row), offs_sl) = (unsafe { new_row(filt) }, unsafe {
        opt_slice(offs, n.max(0) as usize)
    }) else {
        return;
    };
    set_tbm_offsets(row, offs_sl);
    filt.exact_pages += 1;
    filt.tuples += offs_sl.len() as i64;
}

/// Appends one exact page offset mask to `f` in ascending block order.
///
/// # Safety
/// `f` must be a valid `SiftFilter` and `offmask` must point to `SIFT_OFFMASK_WORDS` `u64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_filter_add_page(f: *mut SiftFilter, blk: u32, offmask: *const u64) {
    // SAFETY: caller guarantees `f` is valid and `offmask` holds `SIFT_OFFMASK_WORDS` words.
    let (Some(filt), Some(mask_arr)) = (unsafe { f.as_mut() }, unsafe {
        offmask.cast::<[u64; SIFT_OFFMASK_WORDS]>().as_ref()
    }) else {
        return;
    };
    let page = (blk as usize) & (SIFT_SB_PAGES - 1);
    // SAFETY: `filt` is valid.
    let Some(fs) = (unsafe { open_sb(filt, block_sb(blk)) }) else {
        return;
    };
    fs.pages[page / 64] |= 1u64 << (page & 63);
    // SAFETY: `filt` is valid.
    let Some(row) = (unsafe { new_row(filt) }) else {
        return;
    };
    filt.tuples += copy_page_offmask(row, mask_arr);
    filt.exact_pages += 1;
}

/// Binary-searches `f` for superblock `sb`, returning null when absent.
///
/// # Safety
/// `f` must be a valid `SiftFilter` whose `sb[0..nsb]` is sorted ascending by `.sb`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_filter_sb(f: *const SiftFilter, sb: u32) -> *const SiftFilterSB {
    // SAFETY: caller guarantees `f` is valid and `sb[..nsb]` is sorted by `.sb`.
    let Some(filt) = (unsafe { f.as_ref() }) else {
        return ptr::null();
    };
    // SAFETY: `filt.sb` holds `filt.nsb` readable entries.
    let sbs = unsafe { opt_slice(filt.sb, filt.nsb.max(0) as usize) };
    match sbs.binary_search_by_key(&sb, |e| e.sb) {
        Ok(idx) => &raw const sbs[idx],
        Err(_) => ptr::null(),
    }
}

/// Returns whether filter `f` keeps tuple `key`.
///
/// # Safety
/// `f` must be a valid `SiftFilter`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_filter_has(f: *const SiftFilter, key: u64) -> bool {
    // SAFETY: caller guarantees `f` is valid.
    let Some(filt) = (unsafe { f.as_ref() }) else {
        return false;
    };
    let blk = key_block(key);
    // SAFETY: `filt.sb` holds `filt.nsb` entries; `filt.row` holds `filt.nrow` entries.
    let (sbs, rows) = unsafe {
        (
            opt_slice(filt.sb, filt.nsb.max(0) as usize),
            opt_slice(filt.row, filt.nrow.max(0) as usize),
        )
    };
    let Ok(idx) = sbs.binary_search_by_key(&block_sb(blk), |e| e.sb) else {
        return false;
    };
    let fs = &sbs[idx];
    let page = (blk as usize) & (SIFT_SB_PAGES - 1);
    filter_sb_has_tid(
        &fs.pages,
        &fs.lossy,
        fs.row,
        rows,
        page,
        (key & 0xFFFF) as usize,
    )
}

/// Fills `out[0..SIFT_BLK_PAGES]` with the offset masks for scoring block `b` of `fs`.
///
/// # Safety
/// `f`, `fs`, and `out` must be valid non-null pointers; `out` must have room for
/// `SIFT_BLK_PAGES` rows of `[u64; SIFT_OFFMASK_WORDS]`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_filter_block(
    f: *const SiftFilter,
    fs: *const SiftFilterSB,
    b: i32,
    out: *mut [u64; SIFT_OFFMASK_WORDS],
) {
    // SAFETY: caller guarantees `f`, `fs`, and `out` are valid.
    let (Some(filt), Some(sb), out_sl) = (unsafe { f.as_ref() }, unsafe { fs.as_ref() }, unsafe {
        opt_slice_mut(out, SIFT_BLK_PAGES)
    }) else {
        return;
    };
    if out_sl.is_empty() {
        return;
    }
    // SAFETY: `filt.row` holds `filt.nrow` readable rows.
    let rows = unsafe { opt_slice(filt.row, filt.nrow.max(0) as usize) };
    filter_extract_block(
        &sb.pages,
        &sb.lossy,
        sb.row,
        rows,
        b as usize,
        SIFT_BLK_PAGES,
        out_sl,
    );
}
