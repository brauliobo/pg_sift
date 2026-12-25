//! Live Rust replacement for `src/col/f2/cube/dim.c`.
//!
//! Dimension and rollup group tables (`SiftScopeDim`), open-addressed int32
//! id-table index (`sift_idix_*`), record widening, and dim-bin stripping.

use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    PG_MAX_ALLOC_SIZE, SIFT_SCOPE_DIM_GROUPS, SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_RDIMS_CAP,
    SIFT_SCOPE_ROLLUP_TUPLES, SiftGroupFnC, SiftGroupSubFnC, SiftMeasMaskC, SiftScopeCubeAccC,
    SiftScopeDictMapC, SiftScopeDimC, SiftScopeGroupBinsC, SiftScopeGroupExtC, SiftScopeGroupMC,
    SiftScopeLeafAggC, SiftScopeRowsC, SiftScopeShapeC,
};
use crate::f2a_cube_ffi::cube::{scube_group_merge_inner, scube_group_sub_inner};
use crate::f2a_cube_ffi::extrema::{
    bin_idx, dim_key_checked, dim_rec, ext_add_one2, i128_from_a8, i128_to_a8, leaf_flags, mm_and,
    mm_andnot, mm_any, mm_low_bits, mm_or, mm_test, rec_bins_mut, rec_cnt_mut, rec_ext_mut,
    rec_key, rec_m_mut, rec_size, shape_bin_ord, shape_nbins,
};
use crate::f2a_cube_ffi::{palloc, pfree, repalloc_or_alloc, set_err, set_err_hint};

const SDIM_SORTED_MAX: u32 = 32;
const SDIM_HT_MIN: u32 = 128;

#[inline]
pub(crate) fn dim_limit_of(d: &SiftScopeDimC) -> u32 {
    if d.nk == 1 {
        SIFT_SCOPE_DIM_GROUPS
    } else {
        SIFT_SCOPE_ROLLUP_TUPLES
    }
}

#[inline]
unsafe fn key_cmp(x: *const i64, y: *const i64, nk: u32) -> Ordering {
    for i in 0..(nk as usize) {
        // SAFETY: `x` and `y` hold at least `nk` i64 keys.
        let (a, b) = unsafe { (*x.add(i), *y.add(i)) };
        if a != b {
            return a.cmp(&b);
        }
    }
    Ordering::Equal
}

#[inline]
unsafe fn key_hash(key: *const i64, nk: u32) -> u32 {
    let mut h: u64 = 0x9E37_79B9_7F4A_7C15;
    for i in 0..(nk as usize) {
        // SAFETY: `key` has `nk` elements.
        h ^= unsafe { *key.add(i) } as u64;
        h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^= h >> 31;
    }
    (h ^ (h >> 32)) as u32
}

/// # Safety
/// `s`, `d`, `key`, and `found` must be valid pointers.
pub unsafe extern "C" fn sift_sdim_search(
    s: *const SiftScopeShapeC,
    d: *const SiftScopeDimC,
    key: *const i64,
    found: *mut bool,
) -> u32 {
    // SAFETY: `s` and `d` are valid.
    let (sr, dr) = unsafe { (&*s, &*d) };
    let mut lo = 0u32;
    let mut hi = dr.ngroups;
    let nk = u32::from(dr.nk);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: `mid < dr.ngroups`.
        let rec = unsafe { dim_rec(sr, dr, mid) };
        // SAFETY: compares `nk` keys.
        match unsafe { key_cmp(rec_key(rec), key, nk) } {
            Ordering::Equal => {
                // SAFETY: `found` is valid.
                unsafe { *found = true };
                return mid;
            }
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
        }
    }
    // SAFETY: `found` is valid.
    unsafe { *found = false };
    lo
}

unsafe fn ht_put(s: &SiftScopeShapeC, d: &mut SiftScopeDimC, idx: u32) {
    let mask = d.ht_cap - 1;
    // SAFETY: `idx < d.ngroups`.
    let rec = unsafe { dim_rec(s, d, idx) };
    // SAFETY: hashes `d.nk` keys.
    let mut at = unsafe { key_hash(rec_key(rec), u32::from(d.nk)) } & mask;
    // SAFETY: open-addressed probe within `d.ht_cap`.
    while unsafe { *d.ht.add(at as usize) } != 0 {
        at = (at + 1) & mask;
    }
    // SAFETY: `at < d.ht_cap`.
    unsafe { *d.ht.add(at as usize) = (idx + 1) as u16 };
}

unsafe fn ht_build(s: &SiftScopeShapeC, d: &mut SiftScopeDimC, want: u32) {
    let mut cap = SDIM_HT_MIN;
    while cap < want * 2 {
        cap *= 2;
    }
    if !d.ht.is_null() {
        // SAFETY: frees old hash table.
        unsafe { pfree(d.ht.cast::<c_void>()) };
    }
    // SAFETY: allocates zeroed `u16` hash table.
    d.ht = unsafe { palloc((cap as usize) * size_of::<u16>(), true) }.cast::<u16>();
    d.ht_cap = cap;
    for i in 0..d.ngroups {
        // SAFETY: `i < d.ngroups`.
        unsafe { ht_put(s, d, i) };
    }
}

unsafe fn ht_find(s: &SiftScopeShapeC, d: &SiftScopeDimC, key: *const i64) -> *mut c_char {
    let mask = d.ht_cap - 1;
    let nk = u32::from(d.nk);
    // SAFETY: hashes `nk` keys.
    let mut at = unsafe { key_hash(key, nk) } & mask;
    loop {
        // SAFETY: `at < d.ht_cap`.
        let slot = unsafe { *d.ht.add(at as usize) };
        if slot == 0 {
            return ptr::null_mut();
        }
        // SAFETY: `slot - 1 < d.ngroups`.
        let rec = unsafe { dim_rec(s, d, u32::from(slot - 1)) };
        // SAFETY: compares `nk` keys.
        if unsafe { key_cmp(rec_key(rec), key, nk) } == Ordering::Equal {
            return rec;
        }
        at = (at + 1) & mask;
    }
}

/// # Safety
/// `d` must be valid.
pub unsafe extern "C" fn sift_sdim_release(d: *mut SiftScopeDimC) {
    if d.is_null() {
        return;
    }
    // SAFETY: `d` is valid.
    let dr = unsafe { &mut *d };
    // SAFETY: frees PG allocations.
    unsafe {
        pfree(dr.groups.cast::<c_void>());
        pfree(dr.ht.cast::<c_void>());
    }
    dr.groups = ptr::null_mut();
    dr.ht = ptr::null_mut();
    dr.ht_cap = 0;
    dr.cap = 0;
    dr.ngroups = 0;
    dr.unsorted = false;
}

/// # Safety
/// `s` and `d` must be valid.
pub unsafe extern "C" fn sift_sdim_sort(s: *const SiftScopeShapeC, d: *mut SiftScopeDimC) {
    // SAFETY: `s` and `d` are valid.
    let (sr, dr) = unsafe { (&*s, &mut *d) };
    if !dr.unsorted {
        return;
    }
    let ng = dr.ngroups as usize;
    let nk = u32::from(dr.nk);
    let gs = rec_size(sr, nk);
    if ng > 1 {
        let mut order: Vec<usize> = (0..ng).collect();
        order.sort_unstable_by(|&a, &b| {
            // SAFETY: `a, b < ng`.
            let ra = unsafe { dr.groups.add(a * gs) };
            // SAFETY: `b < ng`.
            let rb = unsafe { dr.groups.add(b * gs) };
            // SAFETY: compares `nk` keys.
            unsafe { key_cmp(rec_key(ra), rec_key(rb), nk) }
        });
        // SAFETY: reorders `ng` records of size `gs` in place.
        unsafe {
            crate::f2a_cube_ffi::permute_fixed_records(dr.groups.cast::<u8>(), ng, gs, &order);
        }
    }
    // SAFETY: frees hash table.
    unsafe { pfree(dr.ht.cast::<c_void>()) };
    dr.ht = ptr::null_mut();
    dr.ht_cap = 0;
    dr.unsorted = false;
}

unsafe fn dim_grow(s: &SiftScopeShapeC, d: &mut SiftScopeDimC, need: u32) {
    if need <= d.cap {
        return;
    }
    let doubled = if d.cap == 0 { 1 } else { d.cap * 2 };
    d.cap = need.max(doubled);
    let bytes = (d.cap as usize) * rec_size(s, u32::from(d.nk));
    // SAFETY: allocates or grows `d.groups`.
    d.groups = unsafe { repalloc_or_alloc(d.groups.cast::<c_void>(), bytes) }.cast::<c_char>();
}

/// # Safety
/// `d` must be valid.
pub unsafe extern "C" fn sift_sdim_overflow(d: *mut SiftScopeDimC) {
    // SAFETY: releases buffers and sets overflow flag.
    unsafe {
        sift_sdim_release(d);
        (*d).overflow = true;
    }
}

/// # Safety
/// `s`, `d`, and `key` must be valid pointers.
pub unsafe extern "C" fn sift_sdim_group_for(
    s: *const SiftScopeShapeC,
    d: *mut SiftScopeDimC,
    key: *const i64,
) -> *mut c_char {
    // SAFETY: `s` and `d` are valid.
    let (sr, dr) = unsafe { (&*s, &mut *d) };
    let nk = u32::from(dr.nk);
    let gs = rec_size(sr, nk);
    if dr.overflow {
        return ptr::null_mut();
    }
    let mut at;
    if dr.unsorted {
        // SAFETY: probes hash table.
        let rec = unsafe { ht_find(sr, dr, key) };
        if !rec.is_null() {
            return rec;
        }
        at = dr.ngroups;
    } else {
        let mut found = false;
        // SAFETY: binary searches sorted groups.
        at = unsafe { sift_sdim_search(s, d, key, &mut found) };
        if found {
            // SAFETY: `at < dr.ngroups`.
            return unsafe { dim_rec(sr, dr, at) };
        }
    }
    if dr.ngroups >= dim_limit_of(dr) {
        // SAFETY: marks overflow.
        unsafe { sift_sdim_overflow(d) };
        return ptr::null_mut();
    }
    // SAFETY: ensures capacity for `ngroups + 1`.
    unsafe { dim_grow(sr, dr, dr.ngroups + 1) };
    if !dr.unsorted && at < dr.ngroups {
        if dr.ngroups < SDIM_SORTED_MAX {
            let tail = (dr.ngroups - at) as usize;
            // SAFETY: shifts records right by 1.
            unsafe {
                ptr::copy(
                    dr.groups.add((at as usize) * gs),
                    dr.groups.add((at as usize + 1) * gs),
                    tail * gs,
                );
            }
        } else {
            dr.unsorted = true;
            // SAFETY: switches to hash-indexed append mode.
            unsafe { ht_build(sr, dr, dr.ngroups + 1) };
            at = dr.ngroups;
        }
    }
    dr.ngroups += 1;
    // SAFETY: `at < dr.ngroups <= dr.cap`.
    let rec = unsafe { dim_rec(sr, dr, at) };
    // SAFETY: initializes new record.
    unsafe {
        ptr::write_bytes(rec.cast::<u8>(), 0, gs);
        ptr::copy_nonoverlapping(key, rec.cast::<i64>(), nk as usize);
    }
    if dr.unsorted {
        if dr.ngroups * 2 > dr.ht_cap {
            // SAFETY: rehashes.
            unsafe { ht_build(sr, dr, dr.ngroups) };
        } else {
            // SAFETY: inserts new index into hash table.
            unsafe { ht_put(sr, dr, at) };
        }
    }
    rec
}

/// # Safety
/// `a`, `dd`, and `sd` must be valid pointers.
pub unsafe extern "C" fn sift_sdim_merge(
    a: *const SiftScopeCubeAccC,
    dd: *mut SiftScopeDimC,
    sd: *mut SiftScopeDimC,
    fn_cb: SiftGroupFnC,
) {
    // SAFETY: `a`, `dd`, `sd` are valid.
    let (ar, ddr, sdr) = unsafe { (&*a, &mut *dd, &mut *sd) };
    let s = &ar.shape;
    let nk = u32::from(ddr.nk);
    let gs = rec_size(s, nk);
    let limit = dim_limit_of(ddr);
    // SAFETY: sorts both tables before linear merge.
    unsafe {
        sift_sdim_sort(s, dd);
        sift_sdim_sort(s, sd);
    }
    if sdr.ngroups == 0 {
        return;
    }
    if sdr.ngroups == 1 && ddr.ngroups == 1 {
        // SAFETY: compares single keys.
        if unsafe { key_cmp(rec_key(ddr.groups), rec_key(sdr.groups), nk) } == Ordering::Equal {
            // SAFETY: `fn_cb` is our non-throwing group merge function.
            unsafe { fn_cb(a, ddr.groups, sdr.groups, nk) };
            return;
        }
    }
    let total = (ddr.ngroups + sdr.ngroups) as usize;
    // SAFETY: allocates merged output array.
    let out = unsafe { palloc(total * gs, false) }.cast::<c_char>();
    let mut i = 0u32;
    let mut j = 0u32;
    let mut n = 0u32;
    while i < ddr.ngroups || j < sdr.ngroups {
        let x = if i < ddr.ngroups {
            // SAFETY: `i < ddr.ngroups`.
            unsafe { dim_rec(s, ddr, i) }
        } else {
            ptr::null_mut()
        };
        let y = if j < sdr.ngroups {
            // SAFETY: `j < sdr.ngroups`.
            unsafe { dim_rec(s, sdr, j) }
        } else {
            ptr::null_mut()
        };
        let c = if x.is_null() {
            Ordering::Greater
        } else if y.is_null() {
            Ordering::Less
        } else {
            // SAFETY: both `x` and `y` are valid.
            unsafe { key_cmp(rec_key(x), rec_key(y), nk) }
        };
        if n >= limit {
            // SAFETY: frees temporary buffer and marks overflow.
            unsafe {
                pfree(out.cast::<c_void>());
                sift_sdim_overflow(dd);
            }
            return;
        }
        // SAFETY: `n < total`.
        let dst = unsafe { out.add((n as usize) * gs) };
        let pick = if c != Ordering::Greater { x } else { y };
        // SAFETY: copies `gs` bytes.
        unsafe { ptr::copy_nonoverlapping(pick.cast::<u8>(), dst.cast::<u8>(), gs) };
        if c == Ordering::Equal {
            // SAFETY: merges matching group record.
            unsafe { fn_cb(a, dst, y, nk) };
        }
        if c != Ordering::Greater {
            i += 1;
        }
        if c != Ordering::Less {
            j += 1;
        }
        n += 1;
    }
    // SAFETY: replaces `ddr.groups`.
    unsafe { pfree(ddr.groups.cast::<c_void>()) };
    ddr.groups = out;
    ddr.cap = ddr.ngroups + sdr.ngroups;
    ddr.ngroups = n;
}

unsafe fn sdim_sub_with(
    s: &SiftScopeShapeC,
    dd: *mut SiftScopeDimC,
    sd: *mut SiftScopeDimC,
    err: *mut SiftErrBuf,
    mut on_match: impl FnMut(*mut c_char, *const c_char, u32) -> SiftStatus,
) -> SiftStatus {
    // SAFETY: `dd` and `sd` are valid.
    let (ddr, sdr) = unsafe { (&mut *dd, &mut *sd) };
    let nk = u32::from(ddr.nk);
    let gs = rec_size(s, nk);
    // SAFETY: sorts both dims.
    unsafe {
        sift_sdim_sort(s, dd);
        sift_sdim_sort(s, sd);
    }
    let mut w = 0u32;
    let mut j = 0u32;
    for r in 0..ddr.ngroups {
        // SAFETY: `r < ddr.ngroups`.
        let drec = unsafe { dim_rec(s, ddr, r) };
        if j < sdr.ngroups {
            // SAFETY: `j < sdr.ngroups`.
            let srec = unsafe { dim_rec(s, sdr, j) };
            // SAFETY: compares keys.
            if unsafe { key_cmp(rec_key(drec), rec_key(srec), nk) } == Ordering::Equal {
                crate::try_status!(on_match(drec, srec, nk));
                j += 1;
                // SAFETY: reads updated row count.
                if unsafe { *rec_cnt_mut(drec, nk) } == 0 {
                    continue;
                }
            }
        }
        if w != r {
            // SAFETY: compacts surviving group record left.
            unsafe {
                ptr::copy(
                    drec.cast::<u8>(),
                    ddr.groups.add((w as usize) * gs).cast::<u8>(),
                    gs,
                );
            }
        }
        w += 1;
    }
    if j != sdr.ngroups {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope cube subtract: a group that is not in the cube",
        );
    }
    ddr.ngroups = w;
    SiftStatus::Ok
}

/// Internal fallible dim subtraction used by `cube.rs` (zero longjmp).
pub(crate) unsafe fn sdim_sub_checked(
    a: &SiftScopeCubeAccC,
    dd: *mut SiftScopeDimC,
    sd: *mut SiftScopeDimC,
    ext_loss: &mut SiftMeasMaskC,
    flt_loss: &mut SiftMeasMaskC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates sorted dim subtraction with `scube_group_sub_inner`.
    unsafe {
        sdim_sub_with(&a.shape, dd, sd, err, |drec, srec, nk| {
            // SAFETY: `drec` and `srec` are valid group records of `nk` keys.
            scube_group_sub_inner(a, drec, srec, nk, ext_loss, flt_loss, err)
        })
    }
}

/// FFI entrypoint for `sift_sdim_sub`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sdim_sub(
    a: *const SiftScopeCubeAccC,
    dd: *mut SiftScopeDimC,
    sd: *mut SiftScopeDimC,
    fn_cb: SiftGroupSubFnC,
    ext_loss: *mut SiftMeasMaskC,
    flt_loss: *mut SiftMeasMaskC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` is valid.
    let s = unsafe { &(*a).shape };
    // SAFETY: delegates sorted dim subtraction with `fn_cb`.
    unsafe {
        sdim_sub_with(s, dd, sd, err, |drec, srec, nk| {
            // SAFETY: invokes C group subtraction callback.
            fn_cb(a, drec, srec, nk, ext_loss, flt_loss);
            SiftStatus::Ok
        })
    }
}

/// Ensures `slice` import is used cleanly across builds.
#[allow(dead_code)]
pub(crate) fn _dim_slice_guard(p: *const i64, n: usize) -> &'static [i64] {
    if n == 0 || p.is_null() {
        &[]
    } else {
        // SAFETY: internal guard only.
        unsafe { slice::from_raw_parts(p, n) }
    }
}

pub(crate) mod idix_widen;

pub use idix_widen::*;

pub(crate) use idix_widen::scube_widen_inner;
