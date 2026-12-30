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
use crate::f2::cube::{palloc, pfree, repalloc_or_alloc};
use core::cmp::Ordering;
use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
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
    unsafe {
        let nk = u32::from(dr.nk);
        let gs = rec_size(sr, nk);
        let res = if nk == 1 {
            let k0 = key[0];
            sift_host::sort::binary_search_usize(0, dr.ngroups as usize, |mid| {
                core::ptr::read_unaligned(dr.groups.add(mid * gs).cast::<i64>()).cmp(&k0)
            })
        } else {
            sift_host::sort::binary_search_usize(0, dr.ngroups as usize, |mid| {
                record_key(dr.groups.add(mid * gs), nk).cmp(key)
            })
        };
        res.map(|i| i as u32).map_err(|i| i as u32)
    }
}
fn ht_put(s: &SiftScopeShapeC, d: &mut SiftScopeDimC, idx: u32) {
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
    unsafe {
        let cap = (want * 2).next_power_of_two().max(SDIM_HT_MIN);
        if !d.ht.is_null() {
            pfree(d.ht);
            d.ht = ptr::null_mut();
            d.ht_cap = 0;
        }
        d.ht = palloc((cap as usize) * size_of::<u16>(), true).cast::<u16>();
        d.ht_cap = cap;
        for i in 0..d.ngroups {
            ht_put(s, d, i);
        }
    }
}
fn ht_find(s: &SiftScopeShapeC, d: &SiftScopeDimC, key: &[i64]) -> *mut c_char {
    unsafe {
        let (mask, nk) = (d.ht_cap - 1, u32::from(d.nk));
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
pub unsafe fn sift_sdim_release(d: *mut SiftScopeDimC) {
    unsafe {
        if d.is_null() {
            return;
        }
        let dr = &mut *d;
        pfree(dr.groups);
        pfree(dr.ht);
        dr.groups = ptr::null_mut();
        dr.ht = ptr::null_mut();
        dr.ht_cap = 0;
        dr.cap = 0;
        dr.ngroups = 0;
        dr.unsorted = false;
    }
}
pub unsafe fn sift_sdim_sort(s: &SiftScopeShapeC, d: *mut SiftScopeDimC) {
    unsafe {
        let (sr, dr) = (s, &mut *d);
        if !dr.unsorted {
            return;
        }
        let (ng, nk) = (dr.ngroups as usize, u32::from(dr.nk));
        let gs = rec_size(sr, nk);
        if ng > 1 {
            let mut order: Vec<usize> = (0..ng).collect();
            sift_host::sort::sort_unstable_by(&mut order[..], &mut |&a, &b| {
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
    d.groups = unsafe { repalloc_or_alloc(d.groups.cast(), bytes) }.cast::<c_char>();
}
pub unsafe fn sift_sdim_overflow(d: *mut SiftScopeDimC) {
    unsafe {
        sift_sdim_release(d);
        (*d).overflow = true;
    }
}
pub unsafe fn sift_sdim_group_for(
    s: &SiftScopeShapeC,
    d: *mut SiftScopeDimC,
    key: *const i64,
) -> *mut c_char {
    unsafe {
        let (sr, dr) = (s, &mut *d);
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
        opt_slice_mut(rec.cast::<u8>(), gs).fill(0);
        {
            let ptr: *mut i64 = rec.cast();
            opt_slice_mut(ptr, nk as usize)
        }
        .copy_from_slice(key);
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
#[inline]
unsafe fn cmp_rec_keys(x: *const c_char, y: *const c_char, nk: u32) -> Ordering {
    unsafe {
        if nk == 1 {
            ptr::read_unaligned(x.cast::<i64>()).cmp(&ptr::read_unaligned(y.cast::<i64>()))
        } else {
            record_key(x, nk).cmp(record_key(y, nk))
        }
    }
}
pub unsafe fn sift_sdim_merge(
    a: *const SiftScopeCubeAccC,
    dd: *mut SiftScopeDimC,
    sd: *mut SiftScopeDimC,
    fn_cb: SiftGroupFnC,
) {
    unsafe {
        let (ar, ddr, sdr) = (&*a, &mut *dd, &mut *sd);
        let (s, nk) = (&ar.shape, u32::from(ddr.nk));
        let gs = rec_size(s, nk);
        let limit = dim_limit_of(ddr);
        sift_sdim_sort(s, dd);
        sift_sdim_sort(s, sd);
        if sdr.ngroups == 0 {
            return;
        }
        if ddr.ngroups == 0 {
            let bytes = (sdr.ngroups as usize) * gs;
            if ddr.cap < sdr.ngroups {
                pfree(ddr.groups);
                ddr.groups = palloc(bytes, false).cast::<c_char>();
                ddr.cap = sdr.ngroups;
            }
            sift_pg_base::guard::copy_opt(
                sdr.groups.cast::<u8>(),
                ddr.groups.cast::<u8>(),
                bytes,
            );
            ddr.ngroups = sdr.ngroups;
            return;
        }
        // Count union size in one sorted key pass: enables zero-alloc in-place merge
        // when sdr's keys are a subset of ddr's, and exact allocation otherwise.
        let (mut i, mut j, mut union_n) = (0u32, 0u32, 0u32);
        loop {
            if i >= ddr.ngroups || j >= sdr.ngroups {
                break;
            }
            match cmp_rec_keys(dim_rec(s, ddr, i), dim_rec(s, sdr, j), nk) {
                Ordering::Less => i += 1,
                Ordering::Equal => {
                    i += 1;
                    j += 1;
                }
                Ordering::Greater => j += 1,
            }
            union_n += 1;
        }
        union_n += (ddr.ngroups - i) + (sdr.ngroups - j);
        if union_n > limit {
            sift_sdim_overflow(dd);
            return;
        }
        if union_n == ddr.ngroups {
            let mut di = 0u32;
            for si in 0..sdr.ngroups {
                let y = dim_rec(s, sdr, si);
                while di != ddr.ngroups {
                    let x = dim_rec(s, ddr, di);
                    match cmp_rec_keys(x, y, nk) {
                        Ordering::Less => di += 1,
                        Ordering::Equal => {
                            fn_cb(a, x, y, nk);
                            di += 1;
                            break;
                        }
                        Ordering::Greater => break,
                    }
                }
            }
            return;
        }
        let out = palloc((union_n as usize) * gs, false).cast::<c_char>();
        let (mut i, mut j, mut n) = (0u32, 0u32, 0u32);
        loop {
            if i >= ddr.ngroups && j >= sdr.ngroups {
                break;
            }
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
                cmp_rec_keys(x, y, nk)
            };
            let dst = out.add((n as usize) * gs);
            let pick = if c != Ordering::Greater { x } else { y };
            sift_pg_base::guard::copy_opt(pick.cast::<u8>(), dst.cast::<u8>(), gs);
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
        ddr.cap = union_n;
        ddr.ngroups = n;
    }
}
unsafe fn sdim_sub_with(
    s: &SiftScopeShapeC,
    dd: *mut SiftScopeDimC,
    sd: *mut SiftScopeDimC,
    mut on_match: impl FnMut(*mut c_char, *const c_char, u32) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (ddr, sdr) = (&mut *dd, &mut *sd);
        let nk = u32::from(ddr.nk);
        let gs = rec_size(s, nk);
        sift_sdim_sort(s, dd);
        sift_sdim_sort(s, sd);
        let (mut w, mut j) = (0u32, 0u32);
        for r in 0..ddr.ngroups {
            let drec = dim_rec(s, ddr, r);
            if j < sdr.ngroups {
                let srec = dim_rec(s, sdr, j);
                if record_key(drec, nk).cmp(record_key(srec, nk)) == Ordering::Equal {
                    on_match(drec, srec, nk)?;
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
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "scope cube subtract: a group that is not in the cube",
            ));
        }
        ddr.ngroups = w;
        Ok(())
    }
}
pub(crate) unsafe fn sdim_sub_checked(
    a: &SiftScopeCubeAccC,
    dd: *mut SiftScopeDimC,
    sd: *mut SiftScopeDimC,
    ext_loss: &mut SiftMeasMaskC,
    flt_loss: &mut SiftMeasMaskC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sdim_sub_with(&a.shape, dd, sd, |drec, srec, nk| {
            scube_group_sub_inner(a, drec, srec, nk, ext_loss, flt_loss)
        })
    }
}
pub(crate) mod idix_widen;
pub(crate) use idix_widen::scube_widen_inner;
pub use idix_widen::*;
