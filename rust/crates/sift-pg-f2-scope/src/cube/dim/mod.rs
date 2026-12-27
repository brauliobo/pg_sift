//! Live Rust replacement for `src/col/f2/cube/dim.c`.
//!
//! Dimension and rollup group tables (`SiftScopeDim`), open-addressed int32
//! id-table index (`sift_idix_*`), record widening, and dim-bin stripping.

use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::cube::abi::{
    PG_MAX_ALLOC_SIZE, SIFT_SCOPE_DIM_GROUPS, SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_RDIMS_CAP,
    SIFT_SCOPE_ROLLUP_TUPLES, SiftGroupFnC, SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeDictMapC,
    SiftScopeDimC, SiftScopeGroupBinsC, SiftScopeGroupExtC, SiftScopeGroupMC, SiftScopeLeafAggC,
    SiftScopeRowsC, SiftScopeShapeC,
};
use crate::f2::cube::cube::{scube_group_merge_inner, scube_group_sub_inner};
use crate::f2::cube::extrema::{
    bin_idx, dim_key_checked, dim_rec, ext_add_one2, i128_from_a8, i128_to_a8, leaf_flags, mm_and,
    mm_andnot, mm_any, mm_low_bits, mm_or, mm_test, rec_bins_mut, rec_cnt_mut, rec_ext_mut,
    rec_key, rec_m_mut, rec_size, shape_bin_ord, shape_nbins,
};
use crate::f2::cube::{palloc, pfree, repalloc_or_alloc, set_err, set_err_hint};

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
unsafe fn record_key<'a>(rec: *const c_char, nk: u32) -> &'a [i64] {
    unsafe { opt_slice(rec_key(rec), nk as usize) }
}

#[inline]
fn key_hash(key: &[i64]) -> u32 {
    let mut h: u64 = 0x9E37_79B9_7F4A_7C15;
    for &value in key {
        h ^= value as u64;
        h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^= h >> 31;
    }
    (h ^ (h >> 32)) as u32
}

pub(crate) fn sift_sdim_search(
    sr: &SiftScopeShapeC,
    dr: &SiftScopeDimC,
    key: &[i64],
) -> Result<u32, u32> {
    let mut lo = 0u32;
    let mut hi = dr.ngroups;
    let nk = u32::from(dr.nk);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: `mid < dr.ngroups`.
        let rec = unsafe { dim_rec(sr, dr, mid) };
        // SAFETY: compares `nk` keys.
        match unsafe { record_key(rec, nk) }.cmp(key) {
            Ordering::Equal => return Ok(mid),
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
        }
    }
    Err(lo)
}

fn ht_put(s: &SiftScopeShapeC, d: &mut SiftScopeDimC, idx: u32) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mask = d.ht_cap - 1;
        let rec = dim_rec(s, d, idx);
        let mut at = key_hash(record_key(rec, u32::from(d.nk))) & mask;
        let slots = opt_slice_mut(d.ht, d.ht_cap as usize);
        while slots[at as usize] != 0 {
            at = (at + 1) & mask;
        }
        slots[at as usize] = (idx + 1) as u16;
    }
}

fn ht_build(s: &SiftScopeShapeC, d: &mut SiftScopeDimC, want: u32) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut cap = SDIM_HT_MIN;
        while cap < want * 2 {
            cap *= 2;
        }
        if !d.ht.is_null() {
            pfree(d.ht);
        }
        d.ht = palloc((cap as usize) * size_of::<u16>(), true).cast::<u16>();
        d.ht_cap = cap;
        for i in 0..d.ngroups {
            ht_put(s, d, i);
        }
    }
}

fn ht_find(s: &SiftScopeShapeC, d: &SiftScopeDimC, key: &[i64]) -> *mut c_char {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mask = d.ht_cap - 1;
        let nk = u32::from(d.nk);
        let mut at = key_hash(key) & mask;
        let slots = opt_slice(d.ht, d.ht_cap as usize);
        loop {
            let slot = slots[at as usize];
            if slot == 0 {
                return ptr::null_mut();
            }
            let rec = dim_rec(s, d, u32::from(slot - 1));
            if record_key(rec, nk) == key {
                return rec;
            }
            at = (at + 1) & mask;
        }
    }
}

/// # Safety
/// `d` must be valid.
pub unsafe fn sift_sdim_release(d: *mut SiftScopeDimC) {
    if d.is_null() {
        return;
    }
    // SAFETY: `d` is valid.
    let dr = unsafe { &mut *d };
    // SAFETY: frees PG allocations.
    unsafe {
        pfree(dr.groups);
        pfree(dr.ht);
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
pub unsafe fn sift_sdim_sort(s: *const SiftScopeShapeC, d: *mut SiftScopeDimC) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (sr, dr) = (&*s, &mut *d);
        if !dr.unsorted {
            return;
        }
        let ng = dr.ngroups as usize;
        let nk = u32::from(dr.nk);
        let gs = rec_size(sr, nk);
        if ng > 1 {
            let mut order: Vec<usize> = (0..ng).collect();
            order.sort_unstable_by(|&a, &b| {
                let (ra, rb) = (dr.groups.add(a * gs), dr.groups.add(b * gs));
                record_key(ra, nk).cmp(record_key(rb, nk))
            });

            crate::f2::cube::permute_fixed_records(dr.groups.cast::<u8>(), ng, gs, &order);
        }
        pfree(dr.ht);
        dr.ht = ptr::null_mut();
        dr.ht_cap = 0;
        dr.unsorted = false;
    }
}

fn dim_grow(s: &SiftScopeShapeC, d: &mut SiftScopeDimC, need: u32) {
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
pub unsafe fn sift_sdim_overflow(d: *mut SiftScopeDimC) {
    // SAFETY: releases buffers and sets overflow flag.
    unsafe {
        sift_sdim_release(d);
        (*d).overflow = true;
    }
}

/// # Safety
/// `s`, `d`, and `key` must be valid pointers.
pub unsafe fn sift_sdim_group_for(
    s: *const SiftScopeShapeC,
    d: *mut SiftScopeDimC,
    key: *const i64,
) -> *mut c_char {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (sr, dr) = (&*s, &mut *d);
        let nk = u32::from(dr.nk);
        let gs = rec_size(sr, nk);
        if dr.overflow {
            return ptr::null_mut();
        }
        let key = opt_slice(key, nk as usize);
        let mut at;
        if dr.unsorted {
            let rec = ht_find(sr, dr, key);
            if !rec.is_null() {
                return rec;
            }
            at = dr.ngroups;
        } else {
            match sift_sdim_search(sr, dr, key) {
                Ok(idx) => return dim_rec(sr, dr, idx),
                Err(idx) => at = idx,
            }
        }
        if dr.ngroups >= dim_limit_of(dr) {
            sift_sdim_overflow(d);
            return ptr::null_mut();
        }
        dim_grow(sr, dr, dr.ngroups + 1);
        if !dr.unsorted && at < dr.ngroups {
            if dr.ngroups < SDIM_SORTED_MAX {
                let tail = (dr.ngroups - at) as usize;

                ptr::copy(
                    dr.groups.add((at as usize) * gs),
                    dr.groups.add((at as usize + 1) * gs),
                    tail * gs,
                );
            } else {
                dr.unsorted = true;
                ht_build(sr, dr, dr.ngroups + 1);
                at = dr.ngroups;
            }
        }
        dr.ngroups += 1;
        let rec = dim_rec(sr, dr, at);

        ptr::write_bytes(rec.cast::<u8>(), 0, gs);
        opt_slice_mut(rec.cast::<i64>(), nk as usize).copy_from_slice(key);

        if dr.unsorted {
            if dr.ngroups * 2 > dr.ht_cap {
                ht_build(sr, dr, dr.ngroups);
            } else {
                ht_put(sr, dr, at);
            }
        }
        rec
    }
}

/// # Safety
/// `a`, `dd`, and `sd` must be valid pointers.
pub unsafe fn sift_sdim_merge(
    a: *const SiftScopeCubeAccC,
    dd: *mut SiftScopeDimC,
    sd: *mut SiftScopeDimC,
    fn_cb: SiftGroupFnC,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (ar, ddr, sdr) = (&*a, &mut *dd, &mut *sd);
        let s = &ar.shape;
        let nk = u32::from(ddr.nk);
        let gs = rec_size(s, nk);
        let limit = dim_limit_of(ddr);

        sift_sdim_sort(s, dd);
        sift_sdim_sort(s, sd);

        if sdr.ngroups == 0 {
            return;
        }
        if sdr.ngroups == 1 && ddr.ngroups == 1 {
            if record_key(ddr.groups, nk).cmp(record_key(sdr.groups, nk)) == Ordering::Equal {
                fn_cb(a, ddr.groups, sdr.groups, nk);
                return;
            }
        }
        let total = (ddr.ngroups + sdr.ngroups) as usize;
        let out = palloc(total * gs, false).cast::<c_char>();
        let mut i = 0u32;
        let mut j = 0u32;
        let mut n = 0u32;
        while i < ddr.ngroups || j < sdr.ngroups {
            let x = if i < ddr.ngroups {
                dim_rec(s, ddr, i)
            } else {
                ptr::null_mut()
            };
            let y = if j < sdr.ngroups {
                dim_rec(s, sdr, j)
            } else {
                ptr::null_mut()
            };
            let c = if x.is_null() {
                Ordering::Greater
            } else if y.is_null() {
                Ordering::Less
            } else {
                record_key(x, nk).cmp(record_key(y, nk))
            };
            if n >= limit {
                pfree(out);
                sift_sdim_overflow(dd);

                return;
            }
            let dst = out.add((n as usize) * gs);
            let pick = if c != Ordering::Greater { x } else { y };
            ptr::copy_nonoverlapping(pick.cast::<u8>(), dst.cast::<u8>(), gs);
            if c == Ordering::Equal {
                fn_cb(a, dst, y, nk);
            }
            if c != Ordering::Greater {
                i += 1;
            }
            if c != Ordering::Less {
                j += 1;
            }
            n += 1;
        }
        pfree(ddr.groups);
        ddr.groups = out;
        ddr.cap = ddr.ngroups + sdr.ngroups;
        ddr.ngroups = n;
    }
}

unsafe fn sdim_sub_with(
    s: &SiftScopeShapeC,
    dd: *mut SiftScopeDimC,
    sd: *mut SiftScopeDimC,
    err: *mut SiftErrBuf,
    mut on_match: impl FnMut(*mut c_char, *const c_char, u32) -> SiftStatus,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (ddr, sdr) = (&mut *dd, &mut *sd);
        let nk = u32::from(ddr.nk);
        let gs = rec_size(s, nk);

        sift_sdim_sort(s, dd);
        sift_sdim_sort(s, sd);

        let mut w = 0u32;
        let mut j = 0u32;
        for r in 0..ddr.ngroups {
            let drec = dim_rec(s, ddr, r);
            if j < sdr.ngroups {
                let srec = dim_rec(s, sdr, j);
                if record_key(drec, nk).cmp(record_key(srec, nk)) == Ordering::Equal {
                    crate::try_status!(on_match(drec, srec, nk));
                    j += 1;
                    if *rec_cnt_mut(drec, nk) == 0 {
                        continue;
                    }
                }
            }
            if w != r {
                ptr::copy(
                    drec.cast::<u8>(),
                    ddr.groups.add((w as usize) * gs).cast::<u8>(),
                    gs,
                );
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

pub(crate) mod idix_widen;

pub use idix_widen::*;

pub(crate) use idix_widen::scube_widen_inner;
