//! C-ABI FFI export for `sift_cbatch_mark_dead` (`src/col/f1/enc/enc.h`),
//! replacing `src/col/f1/batch/dead.c`.

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use core::slice;

use crate::am_table_ffi::host_helpers::{host_alloc, host_free};
use sift_abi::HostMemCtx;
use sift_col_api::schema::SIFT_COLD_FOUND;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_dict::{SiftCDictC, cdict_reset};
use crate::f1::core::batch::sift_cbatch_create;
use crate::f1::core::{SiftCValsC, SiftColBatchC, words_of};

/// Marks rows in `b` matching ascending `keys[0..n]` as dead in `b->dead`.
///
/// # Safety
/// `b` must be a valid writable `SiftColBatch`; `keys` must be readable for `n` elements when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cbatch_mark_dead(b: *mut SiftColBatchC, keys: *const u64, n: c_int) {
    if b.is_null() || keys.is_null() || n <= 0 {
        return;
    }
    // SAFETY: caller guarantees valid `b`.
    let br = unsafe { &mut *b };
    if br.nrows == 0 || br.keys.is_null() {
        return;
    }
    if br.deadrows < br.nrows {
        let words = words_of(br.nrows);
        // SAFETY: allocates zeroed bitmap in `b->mcxt`.
        let dead = unsafe { host_alloc(br.mcxt, words * size_of::<u64>(), 8, true) }.cast::<u64>();
        if dead.is_null() {
            return;
        }
        if br.ndead > 0 && !br.dead.is_null() {
            // SAFETY: `br.dead` has `br.deadrows / 64` words and `dead` has at least `words`.
            unsafe { ptr::copy_nonoverlapping(br.dead, dead, (br.deadrows / 64) as usize) };
        }
        if !br.dead.is_null() {
            // SAFETY: `br.dead` was allocated by host allocator.
            unsafe { host_free(br.dead.cast()) };
        }
        br.dead = dead;
        br.deadrows = (words as u32) * 64;
    }
    // SAFETY: `br.keys` holds `br.nrows` keys; `keys` holds `n` keys.
    let bkeys = unsafe { slice::from_raw_parts(br.keys, br.nrows as usize) };
    // SAFETY: `keys` holds `n` keys.
    let kslice = unsafe { slice::from_raw_parts(keys, n as usize) };
    // SAFETY: `br.dead` holds `br.deadrows / 64` words.
    let dead = unsafe { slice::from_raw_parts_mut(br.dead, (br.deadrows / 64) as usize) };
    let mut r = 0usize;
    for &key in kslice {
        let mut hi = bkeys.len();
        while r < hi {
            let m = r + (hi - r) / 2;
            if bkeys[m] < key {
                r = m + 1;
            } else {
                hi = m;
            }
        }
        if r < bkeys.len() && bkeys[r] == key {
            let w = r >> 6;
            let bit = 1u64 << (r & 63);
            if (dead[w] & bit) == 0 {
                dead[w] |= bit;
                br.ndead += 1;
            }
        }
    }
}

/// C-ABI mirror of `SiftColFoundView` in `src/col/f1/batch/batch.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColFoundViewC {
    pub first: c_int,
    pub end: c_int,
    pub own: *mut SiftColBatchC,
    pub view: SiftColBatchC,
    pub vcol: *mut SiftCValsC,
    pub vdict: *mut *mut SiftCDictC,
}

/// Creates a `SiftColFoundView` for connected index found-flag leaves (`sift_cfound_create`).
///
/// # Safety
/// `mcxt` and `schema` must be valid.
pub unsafe extern "C" fn sift_cfound_create(
    mcxt: *mut HostMemCtx,
    schema: *const SiftColSchema,
) -> *mut SiftColFoundViewC {
    if schema.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `schema` is valid.
    let sr = unsafe { &*schema };
    let ncols = sr.ncols.max(0) as usize;
    // SAFETY: `sr.cols` has `ncols` entries.
    let cols = unsafe { slice::from_raw_parts(sr.cols, ncols) };
    let mut first = ncols as c_int;
    let mut end: c_int = 0;
    for (i, cdef) in cols.iter().enumerate() {
        if (cdef.flags & SIFT_COLD_FOUND) != 0 {
            first = first.min(i as c_int);
            end = (i as c_int) + 1;
        }
    }
    if end == 0 {
        return ptr::null_mut();
    }
    // SAFETY: allocates `SiftColFoundViewC` in `mcxt`.
    let c = unsafe { host_alloc(mcxt, size_of::<SiftColFoundViewC>(), 8, true) }
        .cast::<SiftColFoundViewC>();
    if c.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `c` is freshly allocated and writable.
    let cr = unsafe { &mut *c };
    cr.first = first;
    cr.end = end;
    // SAFETY: creates backing batch in `mcxt`.
    cr.own = unsafe { sift_cbatch_create(mcxt, schema) };
    // SAFETY: allocates column and dict arrays in `mcxt`.
    cr.vcol =
        unsafe { host_alloc(mcxt, ncols * size_of::<SiftCValsC>(), 8, false) }.cast::<SiftCValsC>();
    // SAFETY: allocates dict pointer array in `mcxt`.
    cr.vdict = unsafe { host_alloc(mcxt, ncols * size_of::<*mut SiftCDictC>(), 8, false) }
        .cast::<*mut SiftCDictC>();
    c
}

/// Creates a view over `src` with private storage for found-flag leaves (`sift_cfound_view`).
///
/// # Safety
/// `c` and `src` must be valid.
pub unsafe extern "C" fn sift_cfound_view(
    c: *mut SiftColFoundViewC,
    src: *const SiftColBatchC,
) -> *mut SiftColBatchC {
    if c.is_null() || src.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees valid `c` and `src`.
    let cr = unsafe { &mut *c };
    // SAFETY: `src` is valid.
    let sr = unsafe { &*src };
    // SAFETY: `sr.schema` is valid.
    let ncols = unsafe { (*sr.schema).ncols }.max(0) as usize;
    cr.view = *sr;
    // SAFETY: `cr.own` is valid.
    cr.view.mcxt = unsafe { (*cr.own).mcxt };
    cr.view.image = ptr::null_mut();
    // SAFETY: `sr.col` and `cr.vcol` each hold `ncols` entries.
    unsafe { ptr::copy_nonoverlapping(sr.col, cr.vcol, ncols) };
    // SAFETY: `sr.dict` and `cr.vdict` each hold `ncols` entries.
    unsafe { ptr::copy_nonoverlapping(sr.dict, cr.vdict, ncols) };
    cr.view.col = cr.vcol;
    cr.view.dict = cr.vdict;
    for i in (cr.first as usize)..(cr.end as usize) {
        // SAFETY: `i < ncols` and `v`'s bitmaps hold `v.cap` elements.
        let v = unsafe { &mut *(*cr.own).col.add(i) };
        let cap = v.cap;
        // SAFETY: `v`'s bitmaps hold `cap` elements.
        unsafe { super::reset_cvals_bitmaps(v, cap, false, true) };
        // SAFETY: `i < ncols`.
        let od = unsafe { *(*cr.own).dict.add(i) };
        if !od.is_null() {
            // SAFETY: `od` is valid.
            unsafe { cdict_reset(od) };
        }
        // SAFETY: `i < ncols`.
        unsafe {
            *cr.vcol.add(i) = *v;
            *cr.vdict.add(i) = od;
        }
    }
    &raw mut cr.view
}

/// Commits found-flag leaf state back from the view to `c->own` (`sift_cfound_done`).
///
/// # Safety
/// `c` must be valid.
pub unsafe extern "C" fn sift_cfound_done(c: *mut SiftColFoundViewC) {
    if c.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `c`.
    let cr = unsafe { &mut *c };
    for i in (cr.first as usize)..(cr.end as usize) {
        // SAFETY: `i < ncols`.
        unsafe { *(*cr.own).col.add(i) = *cr.vcol.add(i) };
    }
}
