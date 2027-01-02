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
pub fn sift_sdim_sort(sr: &SiftScopeShapeC, dr: &SiftScopeDimC) {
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
pub fn sift_sdim_group_for(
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
        let sn = sdr.ngroups;
        if sn == 0 {
            return Ok(());
        }
        let dn = ddr.ngroups;
        if dn == 0 {
            let bytes = (sn as usize) * gs;
            if ddr.cap < sn {
                pfree(core::mem::take(&mut ddr.groups));
                ddr.cap = 0;
                let cap = grown_cap(0, gs).max(sn).min(limit);
                ddr.groups = palloc_checked((cap as usize) * gs)?.cast::<c_char>();
                ddr.cap = cap;
            }
            sift_pg_base::guard::copy_opt(sdr.groups.cast::<u8>(), ddr.groups.cast::<u8>(), bytes);
            ddr.ngroups = sn;
            return Ok(());
        }
        let d_base = ddr.groups;
        let s_base = sdr.groups;
        // Fast galloping path when merging a small dim into a larger accumulated dim:
        // binary search each source key monotonically; if all match, merge in-place in O(M log N).
        if sn <= 64 && sn.saturating_mul(4) < dn {
            let mut hits = [0u32; 64];
            let (mut lo, mut misses) = (0usize, 0u32);
            let dn_u = dn as usize;
            for si in 0..(sn as usize) {
                let y = s_base.add(si * gs);
                let found =
                    sift_host::sort::binary_search_usize(lo, dn_u, |mid| cmp_rec_keys(d_base.add(mid * gs), y, nk));
                match found {
                    Ok(idx) => {
                        hits[si] = idx as u32;
                        lo = idx + 1;
                    }
                    Err(ins) => {
                        misses += 1;
                        lo = ins;
                    }
                }
            }
            if misses == 0 {
                for si in 0..(sn as usize) {
                    scube_group_merge_inner(s, d_base.add(hits[si] as usize * gs), s_base.add(si * gs), nk);
                }
                return Ok(());
            }
        }
        let (mut i, mut j, mut union_n) = (0u32, 0u32, 0u32);
        loop {
            if i >= dn || j >= sn {
                break;
            }
            match cmp_rec_keys(d_base.add(i as usize * gs), s_base.add(j as usize * gs), nk) {
                Ordering::Less => i += 1,
                Ordering::Equal => {
                    i += 1;
                    j += 1;
                }
                Ordering::Greater => j += 1,
            }
            union_n += 1;
        }
        union_n += (dn - i) + (sn - j);
        if union_n > limit {
            sift_sdim_overflow(ddr);
            return Ok(());
        }
        if union_n == dn {
            let mut di = 0u32;
            for si in 0..sn {
                let y = s_base.add(si as usize * gs);
                while di != dn {
                    let x = d_base.add(di as usize * gs);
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
            let new_cap = grown_cap(ddr.cap, gs).max(union_n).min(limit);
            let new_buf = palloc_checked((new_cap as usize) * gs)?.cast::<c_char>();
            let (mut ii, mut jj, mut out_i) = (0usize, 0usize, 0usize);
            let (dn_u, sn_u) = (dn as usize, sn as usize);
            loop {
                if ii >= dn_u || jj >= sn_u {
                    break;
                }
                let x = d_base.add(ii * gs);
                let y = s_base.add(jj * gs);
                let dst = new_buf.add(out_i * gs);
                match cmp_rec_keys(x, y, nk) {
                    Ordering::Less => {
                        sift_pg_base::guard::copy_opt(x.cast::<u8>(), dst.cast::<u8>(), gs);
                        ii += 1;
                    }
                    Ordering::Equal => {
                        sift_pg_base::guard::copy_opt(x.cast::<u8>(), dst.cast::<u8>(), gs);
                        scube_group_merge_inner(s, dst, y, nk);
                        ii += 1;
                        jj += 1;
                    }
                    Ordering::Greater => {
                        sift_pg_base::guard::copy_opt(y.cast::<u8>(), dst.cast::<u8>(), gs);
                        jj += 1;
                    }
                }
                out_i += 1;
            }
            if ii < dn_u {
                sift_pg_base::guard::copy_opt(
                    d_base.add(ii * gs).cast::<u8>(),
                    new_buf.add(out_i * gs).cast::<u8>(),
                    (dn_u - ii) * gs,
                );
            } else if jj < sn_u {
                sift_pg_base::guard::copy_opt(
                    s_base.add(jj * gs).cast::<u8>(),
                    new_buf.add(out_i * gs).cast::<u8>(),
                    (sn_u - jj) * gs,
                );
            }
            pfree(d_base);
            ddr.groups = new_buf;
            ddr.cap = new_cap;
            ddr.ngroups = union_n;
            return Ok(());
        }
        let (mut i, mut j, mut n) = (dn, sn, union_n);
        ddr.ngroups = union_n;
        while j > 0 {
            n -= 1;
            let (dst, y) = (d_base.add(n as usize * gs), s_base.add((j - 1) as usize * gs));
            let x = if i > 0 { d_base.add((i - 1) as usize * gs) } else { ptr::null_mut() };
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
