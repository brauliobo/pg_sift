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
#[inline]
fn key_i64_at(rec: &[u8], i: usize) -> i64 {
    let off = i * size_of::<i64>();
    i64::from_ne_bytes(rec[off..off + size_of::<i64>()].try_into().unwrap_or([0; 8]))
}
#[inline]
fn cmp_rec_bytes(x: &[u8], y: &[u8], nk: u32) -> Ordering {
    for i in 0..nk as usize {
        let ord = key_i64_at(x, i).cmp(&key_i64_at(y, i));
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}
pub(crate) fn sift_sdim_search(sr: &SiftScopeShapeC, dr: &SiftScopeDimC, key: &[i64]) -> Result<u32, u32> {
    let (nk, ng) = (u32::from(dr.nk), dr.ngroups as usize);
    let gs = rec_size(sr, nk);
    // SAFETY: `dr.groups` holds `ng` records of `gs` bytes.
    let bytes = unsafe { opt_slice(dr.groups.cast::<u8>(), ng * gs) };
    let res = sift_host::sort::binary_search_usize(0, ng, |mid| {
        let rec = &bytes[mid * gs..];
        for (i, &k) in key.iter().enumerate() {
            let ord = key_i64_at(rec, i).cmp(&k);
            if ord != Ordering::Equal {
                return ord;
            }
        }
        Ordering::Equal
    });
    res.map(|i| i as u32).map_err(|i| i as u32)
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
    if !dr.unsorted.get() {
        return;
    }
    let (ng, nk) = (dr.ngroups as usize, u32::from(dr.nk));
    let gs = rec_size(sr, nk);
    if ng > 1 {
        // SAFETY: `dr.groups` holds `ng` records of `gs` bytes.
        let bytes = unsafe { opt_slice_mut(dr.groups.cast::<u8>(), ng * gs) };
        let mut order: Vec<usize> = (0..ng).collect();
        sift_host::sort::sort_unstable_by(&mut order[..], &mut |&a, &b| {
            cmp_rec_bytes(&bytes[a * gs..], &bytes[b * gs..], nk)
        });
        crate::f2::cube::permute_fixed_records(bytes, gs, &order);
    }
    clear_index(dr);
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
                opt_slice_mut(dr.groups.cast::<u8>(), (dr.ngroups as usize + 1) * gs)
                    .copy_within(at as usize * gs..dr.ngroups as usize * gs, (at as usize + 1) * gs);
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
pub(in crate::cube) fn sift_sdim_merge(
    s: &SiftScopeShapeC,
    ddr: &mut SiftScopeDimC,
    sdr: &SiftScopeDimC,
) -> Result<(), SiftError> {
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
    let (dn_u, sn_u) = (dn as usize, sn as usize);
    // SAFETY: `sdr.groups` holds `sn_u` records and `ddr.groups` holds `dn_u` live records (cap `ddr.cap`) of `gs` bytes.
    unsafe {
        let s_bytes = opt_slice(sdr.groups.cast::<u8>(), sn_u * gs);
        if dn == 0 {
            if ddr.cap < sn {
                pfree(core::mem::take(&mut ddr.groups));
                ddr.cap = 0;
                let cap = grown_cap(0, gs).max(sn).min(limit);
                ddr.groups = palloc_checked((cap as usize) * gs)?.cast::<c_char>();
                ddr.cap = cap;
            }
            opt_slice_mut(ddr.groups.cast::<u8>(), sn_u * gs).copy_from_slice(s_bytes);
            ddr.ngroups = sn;
            return Ok(());
        }
        let d_bytes = opt_slice(ddr.groups.cast::<u8>(), dn_u * gs);
        if sn <= 64 && sn.saturating_mul(4) < dn {
            let mut hits = [0u32; 64];
            let (mut lo, mut misses) = (0usize, 0u32);
            for si in 0..sn_u {
                let y = &s_bytes[si * gs..(si + 1) * gs];
                match sift_host::sort::binary_search_usize(lo, dn_u, |mid| cmp_rec_bytes(&d_bytes[mid * gs..], y, nk)) {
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
                let d_mut = opt_slice_mut(ddr.groups.cast::<u8>(), dn_u * gs);
                for (si, &h) in hits[..sn_u].iter().enumerate() {
                    scube_group_merge_inner(
                        s,
                        d_mut[h as usize * gs..].as_mut_ptr().cast(),
                        s_bytes[si * gs..].as_ptr().cast(),
                        nk,
                    );
                }
                return Ok(());
            }
        }
        let (mut i, mut j, mut union_n) = (0u32, 0u32, 0u32);
        while i < dn && j < sn {
            match cmp_rec_bytes(&d_bytes[i as usize * gs..], &s_bytes[j as usize * gs..], nk) {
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
            let d_mut = opt_slice_mut(ddr.groups.cast::<u8>(), dn_u * gs);
            let mut di = 0usize;
            for y in s_bytes.chunks_exact(gs) {
                while di != dn_u {
                    let x = &mut d_mut[di * gs..(di + 1) * gs];
                    match cmp_rec_bytes(x, y, nk) {
                        Ordering::Less => di += 1,
                        Ordering::Equal => {
                            scube_group_merge_inner(s, x.as_mut_ptr().cast(), y.as_ptr().cast(), nk);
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
            let out_bytes = opt_slice_mut(new_buf.cast::<u8>(), (union_n as usize) * gs);
            let (mut ii, mut jj, mut out_i) = (0usize, 0usize, 0usize);
            while ii < dn_u && jj < sn_u {
                let (x, y) = (&d_bytes[ii * gs..(ii + 1) * gs], &s_bytes[jj * gs..(jj + 1) * gs]);
                let dst = &mut out_bytes[out_i * gs..(out_i + 1) * gs];
                match cmp_rec_bytes(x, y, nk) {
                    Ordering::Less => {
                        dst.copy_from_slice(x);
                        ii += 1;
                    }
                    Ordering::Equal => {
                        dst.copy_from_slice(x);
                        scube_group_merge_inner(s, dst.as_mut_ptr().cast(), y.as_ptr().cast(), nk);
                        ii += 1;
                        jj += 1;
                    }
                    Ordering::Greater => {
                        dst.copy_from_slice(y);
                        jj += 1;
                    }
                }
                out_i += 1;
            }
            if ii < dn_u {
                out_bytes[out_i * gs..].copy_from_slice(&d_bytes[ii * gs..]);
            } else if jj < sn_u {
                out_bytes[out_i * gs..].copy_from_slice(&s_bytes[jj * gs..]);
            }
            pfree(ddr.groups);
            ddr.groups = new_buf;
            ddr.cap = new_cap;
            ddr.ngroups = union_n;
            return Ok(());
        }
        let (mut i, mut j, mut n) = (dn_u, sn_u, union_n as usize);
        ddr.ngroups = union_n;
        let d_mut = opt_slice_mut(ddr.groups.cast::<u8>(), union_n as usize * gs);
        while j > 0 {
            n -= 1;
            let y = &s_bytes[(j - 1) * gs..j * gs];
            let c = if i == 0 { Ordering::Less } else { cmp_rec_bytes(&d_mut[(i - 1) * gs..i * gs], y, nk) };
            if c == Ordering::Less {
                d_mut[n * gs..(n + 1) * gs].copy_from_slice(y);
            } else {
                if i - 1 != n {
                    d_mut.copy_within((i - 1) * gs..i * gs, n * gs);
                }
                if c == Ordering::Equal {
                    scube_group_merge_inner(s, d_mut[n * gs..].as_mut_ptr().cast(), y.as_ptr().cast(), nk);
                }
            }
            i -= usize::from(c != Ordering::Less);
            j -= usize::from(c != Ordering::Greater);
        }
    }
    Ok(())
}
fn sdim_sub_with(
    s: &SiftScopeShapeC,
    ddr: &mut SiftScopeDimC,
    sdr: &SiftScopeDimC,
    mut on_match: impl FnMut(*mut c_char, *const c_char, u32) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    let nk = u32::from(ddr.nk);
    let gs = rec_size(s, nk);
    sift_sdim_sort(s, ddr);
    sift_sdim_sort(s, sdr);
    let (dn_u, sn_u) = (ddr.ngroups as usize, sdr.ngroups as usize);
    // SAFETY: `ddr.groups` and `sdr.groups` hold `dn_u` and `sn_u` records of `gs` bytes.
    unsafe {
        let s_bytes = opt_slice(sdr.groups.cast::<u8>(), sn_u * gs);
        let d_mut = opt_slice_mut(ddr.groups.cast::<u8>(), dn_u * gs);
        let (mut w, mut j) = (0usize, 0usize);
        for r in 0..dn_u {
            if j < sn_u {
                let srec = &s_bytes[j * gs..(j + 1) * gs];
                if cmp_rec_bytes(&d_mut[r * gs..(r + 1) * gs], srec, nk) == Ordering::Equal {
                    let dptr = d_mut[r * gs..].as_mut_ptr().cast::<c_char>();
                    on_match(dptr, srec.as_ptr().cast(), nk)?;
                    j += 1;
                    if *rec_cnt_mut(dptr, nk) == 0 {
                        continue;
                    }
                }
            }
            if w != r {
                d_mut.copy_within(r * gs..(r + 1) * gs, w * gs);
            }
            w += 1;
        }
        if j != sn_u {
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "scope cube subtract: a group that is not in the cube",
            ));
        }
        ddr.ngroups = w as u32;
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
    sdim_sub_with(s, ddr, sdr, |drec, srec, nk| {
        // SAFETY: `drec` and `srec` are live group records of shape `s`.
        unsafe { scube_group_sub_inner(s, drec, srec, nk, meas_mask, ext_loss, flt_loss) }
    })
}
pub(crate) mod idix_widen;
pub(in crate::cube) use idix_widen::scube_widen_inner;
pub use idix_widen::*;
