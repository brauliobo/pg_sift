use crate::f2::cube::abi::{
    SIFT_SCOPE_DIM_GROUPS, SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_RDIMS_CAP, SIFT_SCOPE_ROLLUP_TUPLES, SiftMeasMaskC,
    SiftScopeCubeAccC, SiftScopeDimC, SiftScopeGroupBinsC, SiftScopeGroupExtC, SiftScopeGroupMC, SiftScopeLeafAggC,
    SiftScopeRowsC, SiftScopeShapeC,
};
use crate::f2::cube::cube::{scube_group_merge_inner, scube_group_sub_inner};
use crate::f2::cube::extrema::{
    bin_idx, dim_rec, ext_add_one2_raw, i128_from_a8, i128_to_a8, leaf_flags, mm_and, mm_andnot, mm_any, mm_low_bits,
    mm_or, mm_test, rec_bins_mut, rec_cnt_mut, rec_ext_mut, rec_key, rec_m_mut, rec_size, shape_bin_ord, shape_nbins,
};
use crate::f2::cube::pfree;
use core::cmp::Ordering;
use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{palloc_checked, palloc0_checked, repalloc_checked};
const SDIM_SORTED_MAX: u32 = 32;
const SDIM_HT_MIN: u32 = 128;
#[inline]
pub(crate) fn dim_limit_of(d: &SiftScopeDimC) -> u32 {
    if d.nk == 1 { SIFT_SCOPE_DIM_GROUPS } else { SIFT_SCOPE_ROLLUP_TUPLES }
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
pub(crate) fn sift_sdim_search(sr: &SiftScopeShapeC, dr: &SiftScopeDimC, key: &[i64]) -> Result<u32, u32> {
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
                sift_pg_base::guard::opt_slice(crate::f2::cube::extrema::rec_key(dr.groups.add(mid * gs)), nk as usize)
                    .cmp(key)
            })
        };
        res.map(|i| i as u32).map_err(|i| i as u32)
    }
}
fn ht_put(s: &SiftScopeShapeC, d: &mut SiftScopeDimC, idx: u32) {
    unsafe {
        let mask = d.ht_cap.get() - 1;
        let rec = dim_rec(s, d, idx);
        let mut at =
            key_hash(sift_pg_base::guard::opt_slice(crate::f2::cube::extrema::rec_key(rec), u32::from(d.nk) as usize))
                & mask;
        let slots = opt_slice_mut(d.ht.get(), d.ht_cap.get() as usize);
        while slots[at as usize] != 0 {
            at = (at + 1) & mask;
        }
        slots[at as usize] = (idx + 1) as u16;
    }
}
fn ht_build(s: &SiftScopeShapeC, d: &mut SiftScopeDimC, want: u32) -> Result<(), SiftError> {
    unsafe {
        let cap = (want * 2).next_power_of_two().max(SDIM_HT_MIN);
        pfree(d.ht.take());
        d.ht_cap.set(0);
        let table = palloc0_checked((cap as usize) * size_of::<u16>()).inspect_err(|_| sift_sdim_sort(s, d))?;
        d.ht.set(table.cast());
        d.ht_cap.set(cap);
        for i in 0..d.ngroups {
            ht_put(s, d, i);
        }
    }
    Ok(())
}
fn ht_find(s: &SiftScopeShapeC, d: &SiftScopeDimC, key: &[i64]) -> Option<u32> {
    unsafe {
        let (mask, nk) = (d.ht_cap.get() - 1, u32::from(d.nk));
        let mut at = key_hash(key) & mask;
        let slots = opt_slice(d.ht.get(), d.ht_cap.get() as usize);
        loop {
            let slot = slots[at as usize];
            if slot == 0 {
                return None;
            }
            let rec = dim_rec(s, d, u32::from(slot - 1));
            if sift_pg_base::guard::opt_slice(crate::f2::cube::extrema::rec_key(rec), nk as usize) == key {
                return Some(u32::from(slot - 1));
            }
            at = (at + 1) & mask;
        }
    }
}
pub(in crate::cube) fn clear_index(d: &SiftScopeDimC) {
    unsafe { pfree(d.ht.take()) };
    d.ht_cap.set(0);
    d.unsorted.set(false);
}
pub fn sift_sdim_release(dr: &mut SiftScopeDimC) {
    unsafe {
        pfree(dr.groups);
        clear_index(dr);
        dr.groups = ptr::null_mut();
        dr.cap = 0;
        dr.ngroups = 0;
    }
}
pub unsafe fn sift_sdim_sort(sr: &SiftScopeShapeC, dr: &SiftScopeDimC) {
    unsafe {
        if !dr.unsorted.get() {
            return;
        }
        let (ng, nk) = (dr.ngroups as usize, u32::from(dr.nk));
        let gs = rec_size(sr, nk);
        if ng > 1 {
            let mut order: Vec<usize> = (0..ng).collect();
            sift_host::sort::sort_unstable_by(&mut order[..], &mut |&a, &b| {
                let (ra, rb) = (dr.groups.add(a * gs), dr.groups.add(b * gs));
                sift_pg_base::guard::opt_slice(crate::f2::cube::extrema::rec_key(ra), nk as usize)
                    .cmp(sift_pg_base::guard::opt_slice(crate::f2::cube::extrema::rec_key(rb), nk as usize))
            });
            crate::f2::cube::permute_fixed_records(opt_slice_mut(dr.groups.cast::<u8>(), ng * gs), gs, &order);
        }
        clear_index(dr);
    }
}
const DIM_DOUBLE_MAX: usize = 128 * 1024;
/// Doubles a small table; a large one grows by a quarter, so one step takes a bounded share of the memory left.
const fn grown_cap(cap: u32, rec: usize) -> u32 {
    if cap as usize * rec < DIM_DOUBLE_MAX { if cap == 0 { 1 } else { cap * 2 } } else { cap + cap.div_ceil(4) }
}
fn dim_grow(s: &SiftScopeShapeC, d: &mut SiftScopeDimC, need: u32) -> Result<(), SiftError> {
    if need > d.cap {
        let rec = rec_size(s, u32::from(d.nk));
        let cap = need.max(grown_cap(d.cap, rec));
        d.groups = unsafe { repalloc_checked(d.groups.cast(), cap as usize * rec)? }.cast();
        d.cap = cap;
    }
    Ok(())
}
pub(in crate::cube) fn sift_sdim_overflow(d: &mut SiftScopeDimC) {
    sift_sdim_release(d);
    d.overflow = true;
}
pub unsafe fn sift_sdim_group_for(
    sr: &SiftScopeShapeC,
    dr: &mut SiftScopeDimC,
    key: &[i64],
) -> Result<Option<u32>, SiftError> {
    unsafe {
        let nk = u32::from(dr.nk);
        let gs = rec_size(sr, nk);
        if dr.overflow {
            return Ok(None);
        }
        let key = &key[..nk as usize];
        let mut at;
        if dr.unsorted.get() {
            if let Some(idx) = ht_find(sr, dr, key) {
                return Ok(Some(idx));
            }
            at = dr.ngroups;
        } else {
            match sift_sdim_search(sr, dr, key) {
                Ok(idx) => return Ok(Some(idx)),
                Err(idx) => at = idx,
            }
        }
        if dr.ngroups >= dim_limit_of(dr) {
            sift_sdim_overflow(dr);
            return Ok(None);
        }
        dim_grow(sr, dr, dr.ngroups + 1)?;
        if !dr.unsorted.get() && at < dr.ngroups {
            if dr.ngroups < SDIM_SORTED_MAX {
                let tail = (dr.ngroups - at) as usize;
                ptr::copy(dr.groups.add((at as usize) * gs), dr.groups.add((at as usize + 1) * gs), tail * gs);
            } else {
                ht_build(sr, dr, dr.ngroups + 1)?;
                dr.unsorted.set(true);
                at = dr.ngroups;
            }
        }
        if dr.unsorted.get() && (dr.ngroups + 1) * 2 > dr.ht_cap.get() {
            ht_build(sr, dr, dr.ngroups + 1)?;
        }
        dr.ngroups += 1;
        let rec = dim_rec(sr, dr, at);
        opt_slice_mut(rec.cast::<u8>(), gs).fill(0);
        {
            let ptr: *mut i64 = rec.cast();
            opt_slice_mut(ptr, nk as usize)
        }
        .copy_from_slice(key);
        if dr.unsorted.get() {
            ht_put(sr, dr, at);
        }
        Ok(Some(at))
    }
}
#[inline]
unsafe fn cmp_rec_keys(x: *const c_char, y: *const c_char, nk: u32) -> Ordering {
    unsafe {
        if nk == 1 {
            ptr::read_unaligned(x.cast::<i64>()).cmp(&ptr::read_unaligned(y.cast::<i64>()))
        } else {
            sift_pg_base::guard::opt_slice(crate::f2::cube::extrema::rec_key(x), nk as usize)
                .cmp(sift_pg_base::guard::opt_slice(crate::f2::cube::extrema::rec_key(y), nk as usize))
        }
    }
}
pub(in crate::cube) fn sift_sdim_merge(
    s: &SiftScopeShapeC,
    ddr: &mut SiftScopeDimC,
    sdr: &SiftScopeDimC,
) -> Result<(), SiftError> {
    unsafe {
        let nk = u32::from(ddr.nk);
        let gs = rec_size(s, nk);
        let limit = dim_limit_of(ddr);
        sift_sdim_sort(s, ddr);
        sift_sdim_sort(s, sdr);
        if sdr.ngroups == 0 {
            return Ok(());
        }
        if ddr.ngroups == 0 {
            let bytes = (sdr.ngroups as usize) * gs;
            if ddr.cap < sdr.ngroups {
                pfree(core::mem::take(&mut ddr.groups));
                ddr.cap = 0;
                ddr.groups = palloc_checked(bytes)?.cast::<c_char>();
                ddr.cap = sdr.ngroups;
            }
            sift_pg_base::guard::copy_opt(sdr.groups.cast::<u8>(), ddr.groups.cast::<u8>(), bytes);
            ddr.ngroups = sdr.ngroups;
            return Ok(());
        }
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
            sift_sdim_overflow(ddr);
            return Ok(());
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
                            scube_group_merge_inner(s, x, y, nk);
                            di += 1;
                            break;
                        }
                        Ordering::Greater => break,
                    }
                }
            }
            return Ok(());
        }
        if ddr.cap < union_n {
            ddr.groups = repalloc_checked(ddr.groups.cast(), (union_n as usize) * gs)?.cast::<c_char>();
            ddr.cap = union_n;
        }
        let (mut i, mut j, mut n) = (ddr.ngroups, sdr.ngroups, union_n);
        ddr.ngroups = union_n;
        while j > 0 {
            n -= 1;
            let (dst, y) = (dim_rec(s, ddr, n), dim_rec(s, sdr, j - 1));
            let x = if i > 0 { dim_rec(s, ddr, i - 1) } else { ptr::null_mut() };
            let c = if x.is_null() { Ordering::Less } else { cmp_rec_keys(x, y, nk) };
            let pick = if c == Ordering::Less { y } else { x };
            if pick != dst {
                sift_pg_base::guard::copy_opt(pick.cast::<u8>(), dst.cast::<u8>(), gs);
            }
            if c == Ordering::Equal {
                scube_group_merge_inner(s, dst, y, nk);
            }
            i -= u32::from(c != Ordering::Less);
            j -= u32::from(c != Ordering::Greater);
        }
    }
    Ok(())
}
unsafe fn sdim_sub_with(
    s: &SiftScopeShapeC,
    ddr: &mut SiftScopeDimC,
    sdr: &SiftScopeDimC,
    mut on_match: impl FnMut(*mut c_char, *const c_char, u32) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nk = u32::from(ddr.nk);
        let gs = rec_size(s, nk);
        sift_sdim_sort(s, ddr);
        sift_sdim_sort(s, sdr);
        let (mut w, mut j) = (0u32, 0u32);
        for r in 0..ddr.ngroups {
            let drec = dim_rec(s, ddr, r);
            if j < sdr.ngroups {
                let srec = dim_rec(s, sdr, j);
                if sift_pg_base::guard::opt_slice(crate::f2::cube::extrema::rec_key(drec), nk as usize)
                    .cmp(sift_pg_base::guard::opt_slice(crate::f2::cube::extrema::rec_key(srec), nk as usize))
                    == Ordering::Equal
                {
                    on_match(drec, srec, nk)?;
                    j += 1;
                    if *rec_cnt_mut(drec, nk) == 0 {
                        continue;
                    }
                }
            }
            if w != r {
                ptr::copy(drec.cast::<u8>(), ddr.groups.add((w as usize) * gs).cast::<u8>(), gs);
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
pub(in crate::cube) fn sdim_sub_checked(
    s: &SiftScopeShapeC,
    ddr: &mut SiftScopeDimC,
    sdr: &SiftScopeDimC,
    meas_mask: SiftMeasMaskC,
    ext_loss: &mut SiftMeasMaskC,
    flt_loss: &mut SiftMeasMaskC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sdim_sub_with(s, ddr, sdr, |drec, srec, nk| {
            scube_group_sub_inner(s, drec, srec, nk, meas_mask, ext_loss, flt_loss)
        })
    }
}
pub(crate) mod idix_widen;
pub(in crate::cube) use idix_widen::scube_widen_inner;
pub use idix_widen::*;
