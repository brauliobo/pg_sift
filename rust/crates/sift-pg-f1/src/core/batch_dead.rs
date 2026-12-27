use crate::core::batch::sift_cbatch_create;
use crate::core::{SiftCValsC, SiftColBatchC, words_of};
use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::{SiftCDictC, cdict_reset};
use crate::table::host_helpers::{host_alloc, host_free};
use core::ffi::c_int;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::HostMemCtx;
use sift_col_api::schema::SIFT_COLD_FOUND;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cbatch_mark_dead(b: *mut SiftColBatchC, keys: *const u64, n: c_int) {
    unsafe {
        if b.is_null() || keys.is_null() || n <= 0 {
            return;
        }
        let br = &mut *b;
        if br.nrows == 0 || br.keys.is_null() {
            return;
        }
        if br.deadrows < br.nrows {
            let words = words_of(br.nrows);
            let dead = host_alloc(br.mcxt, words * size_of::<u64>(), 8, true).cast::<u64>();
            if dead.is_null() {
                return;
            }
            if br.ndead > 0 && !br.dead.is_null() {
                ptr::copy_nonoverlapping(br.dead, dead, (br.deadrows / 64) as usize);
            }
            if !br.dead.is_null() {
                host_free(br.dead);
            }
            br.dead = dead;
            br.deadrows = (words as u32) * 64;
        }
        let (bkeys, kslice, dead) = (
            slice::from_raw_parts(br.keys, br.nrows as usize),
            slice::from_raw_parts(keys, n as usize),
            slice::from_raw_parts_mut(br.dead, (br.deadrows / 64) as usize),
        );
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
pub unsafe extern "C" fn sift_cfound_create(
    mcxt: *mut HostMemCtx,
    schema: *const SiftColSchema,
) -> *mut SiftColFoundViewC {
    unsafe {
        if schema.is_null() {
            return ptr::null_mut();
        }
        let sr = &*schema;
        let ncols = sr.ncols.max(0) as usize;
        let cols = slice::from_raw_parts(sr.cols, ncols);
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
        let c =
            host_alloc(mcxt, size_of::<SiftColFoundViewC>(), 8, true).cast::<SiftColFoundViewC>();
        if c.is_null() {
            return ptr::null_mut();
        }
        let cr = &mut *c;
        cr.first = first;
        cr.end = end;
        cr.own = sift_cbatch_create(mcxt, schema);
        cr.vcol = host_alloc(mcxt, ncols * size_of::<SiftCValsC>(), 8, false).cast::<SiftCValsC>();
        cr.vdict = host_alloc(mcxt, ncols * size_of::<*mut SiftCDictC>(), 8, false)
            .cast::<*mut SiftCDictC>();
        c
    }
}
pub unsafe extern "C" fn sift_cfound_view(
    c: *mut SiftColFoundViewC,
    src: *const SiftColBatchC,
) -> *mut SiftColBatchC {
    unsafe {
        if c.is_null() || src.is_null() {
            return ptr::null_mut();
        }
        let (cr, sr) = (&mut *c, &*src);
        let ncols = (*sr.schema).ncols.max(0) as usize;
        cr.view = *sr;
        cr.view.mcxt = (*cr.own).mcxt;
        cr.view.image = ptr::null_mut();
        ptr::copy_nonoverlapping(sr.col, cr.vcol, ncols);
        ptr::copy_nonoverlapping(sr.dict, cr.vdict, ncols);
        cr.view.col = cr.vcol;
        cr.view.dict = cr.vdict;
        for i in (cr.first as usize)..(cr.end as usize) {
            let v = &mut *(*cr.own).col.add(i);
            let cap = v.cap;
            super::reset_cvals_bitmaps(v, cap, false, true);
            let od = *(*cr.own).dict.add(i);
            if !od.is_null() {
                cdict_reset(od);
            }
            *cr.vcol.add(i) = *v;
            *cr.vdict.add(i) = od;
        }
        &raw mut cr.view
    }
}
pub unsafe extern "C" fn sift_cfound_done(c: *mut SiftColFoundViewC) {
    unsafe {
        if c.is_null() {
            return;
        }
        let cr = &mut *c;
        for i in (cr.first as usize)..(cr.end as usize) {
            *(*cr.own).col.add(i) = *cr.vcol.add(i);
        }
    }
}
