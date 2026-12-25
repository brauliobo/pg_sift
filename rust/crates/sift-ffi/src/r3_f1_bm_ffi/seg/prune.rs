//! Format 1 segment zone sampling and zone-based unit pruning (`seg/prune.c` + tail of `seg/zone.c`).

use core::ffi::c_int;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SIFT_COLS_INT, SIFT_COLS_STR};
use crate::flip2_f1::ctest::{
    SIFT_CT_ISNULL, SIFT_CT_LUT, SIFT_CT_NONE, SIFT_CT_NONNULL, SIFT_CT_NOTNULL, SIFT_CT_NRANGE,
    SIFT_CT_NSET, SIFT_CT_RANGE, SIFT_CT_SET, SIFT_CT_STRS, SiftCTestC, sift_ctest_zone,
};
use crate::flip2_f1::f1_limit;
use crate::flip2_f1::pagg_read::sift_cpagg_census;
use crate::flip2_f1::pagg_types::{SIFT_PAGG_ROLLUP_TUPLES, SiftCPaggCensusC, SiftCPaggSpecC};
use crate::flip2_f1::store_card::SiftColZonesC;
use crate::flip2_f1::{SIFT_COLZ_INLINE, SIFT_COLZ_OVERFLOW, SiftCZoneC};
use crate::r3_f1_bm_ffi::abi::{
    LstHeaderC, SIFT_COL_FORMAT_MINMAX, SIFT_COL_FORMAT_ROWS, SIFT_COL_MAX_COLS, ZoneArraysC,
};
use crate::r3_f1_bm_ffi::seg::gorder_sub::{seg_gord_dirent_impl, seg_gord_leaf_impl};
use crate::r3_f1_bm_ffi::seg::sets::cseg_prune_sets_impl;
use crate::r3_f1_bm_ffi::seg::zone_prune::{
    cseg_kinds_exact_impl, cseg_leaf_stats_impl, lst_block, lst_sample, sample_zone,
    sift_col_leaf_stats_init, zone_arrays_impl,
};
use crate::r3_f1_bm_ffi::seg::{
    SIFT_COL_ZONE_SAMPLE, SiftColLeafStatsC, SiftColSegmentC, sift_r3_colk_zone_notnull,
    sift_r3_colk_zone_range, sift_r3_colk_zone_set, sift_r3_cseg_cube, sift_r3_cseg_ecube,
};

const PAGG_ECUBE_MINOR: i32 = 4;

/// FFI entrypoint for `sift_cseg_gorder_chunks`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_gorder_chunks(
    seg: *mut SiftColSegmentC,
    col: c_int,
    flags: u32,
    complete_only: bool,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg.schema` is valid.
        let ncols = unsafe { (*(*seg).schema).ncols };
        let mut n = 0.0f64;
        for k in 0..2 {
            let slot = col + k * ncols;
            // SAFETY: loads global order header if present.
            let Some(g) = (unsafe { seg_gord_leaf_impl(seg, slot)? }) else {
                continue;
            };
            // SAFETY: `g` is valid.
            let gr = unsafe { &*g };
            if complete_only && (gr.hdr.vtotal != 0 || gr.hdr.quant == 0) {
                continue;
            }
            for c in 0..gr.hdr.chunks {
                // SAFETY: reads directory entry `c`.
                let d = unsafe { seg_gord_dirent_impl(seg, g, slot, c)? };
                if (d.pad & flags) != 0 {
                    n += 1.0;
                }
            }
        }
        // SAFETY: `out` is valid.
        unsafe { *out = n };
        Ok(())
    })
}

unsafe fn sample_offer(zs: &mut SiftColZonesC) -> bool {
    let at = zs.seen;
    zs.seen += 1;
    if !at.is_multiple_of(zs.stride) {
        return false;
    }
    if zs.n == SIFT_COL_ZONE_SAMPLE {
        for c in 0..(zs.ncols as usize) {
            // SAFETY: `zs.lo` and `zs.hi` cover `zs.ncols`.
            let lo = unsafe { *zs.lo.add(c) };
            // SAFETY: `zs.hi.add` is valid and within bounds per caller contract.
            let hi = unsafe { *zs.hi.add(c) };
            if !lo.is_null() {
                for k in 0..((SIFT_COL_ZONE_SAMPLE as usize) / 2) {
                    // SAFETY: `2 * k < SIFT_COL_ZONE_SAMPLE`.
                    unsafe {
                        *lo.add(k) = *lo.add(2 * k);
                        *hi.add(k) = *hi.add(2 * k);
                    }
                }
            }
        }
        zs.n /= 2;
        zs.stride *= 2;
        if !at.is_multiple_of(zs.stride) {
            return false;
        }
    }
    true
}

/// FFI entrypoint for `sift_cseg_zone_sample`.
///
/// # Safety
/// `seg`, `zs`, and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_zone_sample(
    seg: *mut SiftColSegmentC,
    zs: *mut SiftColZonesC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` and `zs` are valid.
        let s = unsafe { &*seg };
        // SAFETY: `zs` is valid and properly aligned per caller contract.
        let zsr = unsafe { &mut *zs };
        // SAFETY: `s.schema` is valid and non-null per caller contract.
        let ncols = unsafe { (*s.schema).ncols as usize }.min(zsr.ncols as usize);
        // SAFETY: loads optional `LstHeader` block.
        let blk = unsafe { lst_block(seg) }?;
        let mut smp = [ptr::null::<i64>(); SIFT_COL_MAX_COLS];
        let mut fast = !blk.is_null();
        for (c, slot) in smp.iter_mut().enumerate().take(ncols) {
            // SAFETY: `zsr.lo` covers `zsr.ncols`.
            if !unsafe { (*zsr.lo.add(c)).is_null() } && fast {
                // SAFETY: `blk` is valid.
                *slot = unsafe { lst_sample(blk, c) };
                if slot.is_null() {
                    fast = false;
                }
            }
        }
        if fast {
            // SAFETY: `blk` starts with `LstHeaderC`.
            let ns = unsafe { (*blk.cast::<LstHeaderC>()).nsample as usize };
            for k in 0..ns {
                // SAFETY: offers sample candidate.
                if !unsafe { sample_offer(zsr) } {
                    continue;
                }
                let dst = zsr.n as usize;
                for (c, &sp) in smp.iter().enumerate().take(ncols) {
                    if !sp.is_null() {
                        // SAFETY: `sp` has `2 * ns` entries and `zsr.lo/hi[c]` have `SIFT_COL_ZONE_SAMPLE`.
                        unsafe {
                            *(*zsr.lo.add(c)).add(dst) = *sp.add(k);
                            *(*zsr.hi.add(c)).add(dst) = *sp.add(ns + k);
                        }
                    }
                }
                zsr.n += 1;
            }
            zsr.units += u64::from(s.nsb);
            return Ok(());
        }
        let mut z = [ptr::null::<ZoneArraysC>(); SIFT_COL_MAX_COLS];
        for (c, slot) in z.iter_mut().enumerate().take(ncols) {
            // SAFETY: `zsr.lo` covers `zsr.ncols`.
            if !unsafe { (*zsr.lo.add(c)).is_null() } {
                // SAFETY: loads zone arrays for leaf `c`.
                *slot = unsafe { zone_arrays_impl(seg, c as c_int)? };
            }
        }
        for u in 0..s.nsb {
            // SAFETY: offers sample candidate.
            if !unsafe { sample_offer(zsr) } {
                continue;
            }
            let dst = zsr.n as usize;
            for (c, &zp) in z.iter().enumerate().take(ncols) {
                if !zp.is_null() {
                    // SAFETY: `zp` is valid and `u < s.nsb`.
                    let (lo, hi) = unsafe { sample_zone(&*zp, u) };
                    // SAFETY: `dst < SIFT_COL_ZONE_SAMPLE`.
                    unsafe {
                        *(*zsr.lo.add(c)).add(dst) = lo;
                        *(*zsr.hi.add(c)).add(dst) = hi;
                    }
                }
            }
            zsr.n += 1;
        }
        zsr.units += u64::from(s.nsb);
        Ok(())
    })
}

/* ---------- prune.c ---------- */

/// FFI entrypoint for `sift_cseg_preagg_units`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_preagg_units(
    seg: *mut SiftColSegmentC,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let nsb = unsafe { (*seg).nsb };
        let mut n = 0u32;
        for u in 0..nsb {
            let mut len = 0u32;
            let mut c = ptr::null();
            crate::guard::host_try(|eb| {
                // SAFETY: calls `sift_cseg_cube`.
                unsafe { sift_r3_cseg_cube(seg, u, &mut len, &mut c, eb) }
            })?;
            if !c.is_null() {
                n += 1;
                continue;
            }
            let mut ec = ptr::null();
            crate::guard::host_try(|eb| {
                // SAFETY: calls `sift_cseg_ecube`.
                unsafe { sift_r3_cseg_ecube(seg, u, &mut len, &mut ec, eb) }
            })?;
            if !ec.is_null() {
                n += 1;
            }
        }
        // SAFETY: `out` is valid.
        unsafe { *out = n };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_pre_census`.
///
/// # Safety
/// `seg`, `spec`, `c`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_pre_census(
    seg: *mut SiftColSegmentC,
    spec: *const SiftCPaggSpecC,
    setting: c_int,
    sample: u32,
    c: *mut SiftCPaggCensusC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg`, `spec`, `c` are valid.
        let s = unsafe { &*seg };
        // SAFETY: `spec` is valid and properly aligned per caller contract.
        let sp = unsafe { &*spec };
        // SAFETY: checks whether kinds are exact.
        let exact = unsafe { cseg_kinds_exact_impl(seg) }?;
        let minmax =
            sp.minmax && sp.ndims > 0 && setting >= i32::from(SIFT_COL_FORMAT_MINMAX) && exact;
        let n = if sample > 0 { sample.min(s.nsb) } else { s.nsb };
        // SAFETY: zeroes output census.
        unsafe { ptr::write_bytes(c, 0, 1) };
        for k in 0..n {
            let u = (u64::from(k) * u64::from(s.nsb) / u64::from(n)) as u32;
            let mut len = 0u32;
            let mut elen = 0u32;
            let mut cube = ptr::null();
            let mut ecube = ptr::null();
            crate::guard::host_try(|eb| {
                // SAFETY: reads unit cube and element cube.
                unsafe { sift_r3_cseg_cube(seg, u, &mut len, &mut cube, eb) }
            })?;
            crate::guard::host_try(|eb| {
                // SAFETY: reads unit element cube.
                unsafe { sift_r3_cseg_ecube(seg, u, &mut elen, &mut ecube, eb) }
            })?;
            // SAFETY: `sift_cpagg_census` is a Rust FFI helper.
            unsafe {
                sift_cpagg_census(
                    s.schema,
                    spec,
                    minmax,
                    cube,
                    if cube.is_null() { 0 } else { len },
                    ecube,
                    if ecube.is_null() { 0 } else { elen },
                    c,
                );
            }
        }
        Ok(())
    })
}

unsafe fn leaf_fits(seg: *mut SiftColSegmentC, leaf: c_int, cap: u32) -> Result<bool, SiftError> {
    // SAFETY: `seg.schema` is valid.
    let def = unsafe { &*(*(*seg).schema).cols.add(leaf as usize) };
    let mut ls = SiftColLeafStatsC::default();
    // SAFETY: initializes and populates `ls`.
    unsafe { sift_col_leaf_stats_init(&mut ls) };
    // SAFETY: computes leaf stats.
    unsafe { cseg_leaf_stats_impl(seg, leaf, &mut ls) }?;
    if ls.nvals == ls.nnull {
        return Ok(false);
    }
    if def.store == SIFT_COLS_STR {
        return Ok(!ls.inl && ls.dict_n <= cap);
    }
    Ok(def.store == SIFT_COLS_INT
        && ls.has_range
        && (ls.max as f64) - (ls.min as f64) + 1.0 <= f64::from(cap))
}

/// FFI entrypoint for `sift_cseg_pre_stale`.
///
/// # Safety
/// `seg`, `spec`, `c`, `out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_pre_stale(
    seg: *mut SiftColSegmentC,
    spec: *const SiftCPaggSpecC,
    setting: c_int,
    c: *const SiftCPaggCensusC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg`, `spec`, and `c` are valid.
        let s = unsafe { &*seg };
        // SAFETY: `spec` is valid and properly aligned per caller contract.
        let sp = unsafe { &*spec };
        // SAFETY: `c` is valid and properly aligned per caller contract.
        let cr = unsafe { &*c };
        if cr.odd > 0 {
            // SAFETY: `out` is valid.
            unsafe { *out = true };
            return Ok(());
        }
        if cr.units == 0 {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        for i in 0..(sp.ndims as usize) {
            let cap = if sp.fixed {
                sp.max_groups
            } else {
                sp.max_groups.min(32)
            };
            // SAFETY: checks whether dim fits.
            if !sp.dim[i].cal
                && cr.dim[i] == 0
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `leaf_fits`.
                && unsafe { leaf_fits(seg, c_int::from(sp.dim[i].leaf), cap)? }
            {
                // SAFETY: `out` is valid.
                unsafe { *out = true };
                return Ok(());
            }
        }
        if setting >= PAGG_ECUBE_MINOR {
            let rcap = f1_limit(c"rollup_tuples", SIFT_PAGG_ROLLUP_TUPLES as i64) as u32;
            for r in 0..(sp.nrollups as usize) {
                let rows = sp.rollup[r].list < 0;
                // SAFETY: checks exact kinds when needed.
                if rows
                    && (setting < i32::from(SIFT_COL_FORMAT_ROWS)
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_kinds_exact_impl`.
                        || !unsafe { cseg_kinds_exact_impl(seg)? })
                {
                    continue;
                }
                let mut fits = sp.rfixed || rows || i32::from(s.entry.format) < PAGG_ECUBE_MINOR;
                if sp.rfixed || rows {
                    for d in 0..(sp.rollup[r].ndims as usize) {
                        if !fits {
                            break;
                        }
                        // SAFETY: checks whether rollup dim fits.
                        fits = unsafe { leaf_fits(seg, c_int::from(sp.rollup[r].dim[d]), rcap)? };
                    }
                }
                if cr.roll[r] == 0 && fits {
                    // SAFETY: `out` is valid.
                    unsafe { *out = true };
                    return Ok(());
                }
            }
        }
        // SAFETY: `out` is valid.
        unsafe { *out = false };
        Ok(())
    })
}

fn set_meets_i64(set: &[i64], lo: i64, hi: i64) -> bool {
    let idx = set.partition_point(|&v| v < lo);
    idx < set.len() && set[idx] <= hi
}

#[allow(clippy::too_many_arguments)]
unsafe fn prune_notnull_and_sets(
    seg: *mut SiftColSegmentC,
    col: c_int,
    z: &ZoneArraysC,
    t: &SiftCTestC,
    keep: *mut u64,
    lo: u32,
    hi: u32,
    n: u32,
    ulo: u32,
    uhi: u32,
    sets: bool,
    setcut: *mut u64,
    kw: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: runs notnull and optional fold-set zone kernels.
    unsafe {
        sift_r3_colk_zone_notnull(z.nnull.add(lo as usize), z.nvals.add(lo as usize), n, kw);
        if t.fold_valid && !z.set.is_null() {
            sift_r3_colk_zone_set(z.set.add(lo as usize), n, t.fold.as_ptr(), kw);
        }
    }
    if sets {
        // SAFETY: prunes using small-set summaries.
        unsafe { cseg_prune_sets_impl(seg, col, t, keep, ulo.max(lo), uhi.min(hi), setcut)? };
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
unsafe fn prune_words(
    seg: *mut SiftColSegmentC,
    col: c_int,
    t: &SiftCTestC,
    keep: *mut u64,
    ulo: u32,
    uhi: u32,
    setcut: *mut u64,
    z: &ZoneArraysC,
    lo: u32,
    hi: u32,
    sets: bool,
) -> Result<(), SiftError> {
    let n = hi - lo;
    let nw = (n as usize).div_ceil(64);
    // SAFETY: `keep` covers `lo / 64 + nw`.
    let kw = unsafe { keep.add((lo as usize) / 64) };
    let mut tmp = vec![0u64; nw.div_ceil(8) * 8 + 8];
    let save = if z.any_ovf || z.any_inl {
        // SAFETY: `kw` has `nw` words.
        Some(unsafe { core::slice::from_raw_parts(kw, nw) }.to_vec())
    } else {
        None
    };

    match t.kind {
        SIFT_CT_NONE => {
            // SAFETY: zeroes `nw` words in `kw`.
            unsafe { ptr::write_bytes(kw, 0, nw) };
        }
        SIFT_CT_SET | SIFT_CT_RANGE => {
            // SAFETY: runs zone range kernel.
            unsafe {
                sift_r3_colk_zone_range(
                    z.min.add(lo as usize),
                    z.max.add(lo as usize),
                    n,
                    t.lo,
                    t.hi,
                    tmp.as_mut_ptr(),
                );
                for (w, &tw) in tmp.iter().enumerate().take(nw) {
                    *kw.add(w) &= tw;
                }
            }
            if t.kind == SIFT_CT_SET {
                // SAFETY: `t.set` has `t.nset` sorted values.
                let set_slice = unsafe { core::slice::from_raw_parts(t.set, t.nset as usize) };
                for u in lo..hi {
                    let wi = (u as usize) / 64;
                    let bit = 1u64 << (u % 64);
                    // SAFETY: `u < nsb` and `wi` in `keep`.
                    unsafe {
                        if (*keep.add(wi) & bit) != 0
                            && *z.nnull.add(u as usize) < *z.nvals.add(u as usize)
                            && !set_meets_i64(
                                set_slice,
                                *z.min.add(u as usize),
                                *z.max.add(u as usize),
                            )
                        {
                            *keep.add(wi) &= !bit;
                        }
                    }
                }
            }
            // SAFETY: runs notnull, optional fold-set, and small-set summary pruning.
            unsafe {
                prune_notnull_and_sets(seg, col, z, t, keep, lo, hi, n, ulo, uhi, sets, setcut, kw)?
            };
        }
        SIFT_CT_LUT => {
            // SAFETY: runs notnull, optional fold-set, and small-set summary pruning.
            unsafe {
                prune_notnull_and_sets(seg, col, z, t, keep, lo, hi, n, ulo, uhi, sets, setcut, kw)?
            };
        }
        SIFT_CT_NONNULL | SIFT_CT_NOTNULL | SIFT_CT_NSET | SIFT_CT_STRS => {
            // SAFETY: runs notnull zone kernel.
            unsafe {
                sift_r3_colk_zone_notnull(
                    z.nnull.add(lo as usize),
                    z.nvals.add(lo as usize),
                    n,
                    kw,
                );
            }
        }
        SIFT_CT_ISNULL => {
            for u in lo..hi {
                // SAFETY: `u < nsb`.
                if unsafe { *z.nnull.add(u as usize) } == 0 {
                    // SAFETY: within `keep`.
                    unsafe { *keep.add((u as usize) / 64) &= !(1u64 << (u % 64)) };
                }
            }
        }
        SIFT_CT_NRANGE => {
            for u in lo..hi {
                // SAFETY: `u < nsb`.
                unsafe {
                    let nn = *z.nnull.add(u as usize);
                    let nv = *z.nvals.add(u as usize);
                    if (nn < nv && *z.min.add(u as usize) >= t.lo && *z.max.add(u as usize) <= t.hi)
                        || nn == nv
                    {
                        *keep.add((u as usize) / 64) &= !(1u64 << (u % 64));
                    }
                }
            }
        }
        _ => {}
    }

    if let Some(save) = save {
        if z.any_inl {
            for u in lo..hi {
                // SAFETY: `u < nsb`.
                let fl = unsafe { *z.flags.add(u as usize) };
                if (fl & SIFT_COLZ_INLINE) != 0 {
                    // SAFETY: `u < nsb`.
                    let uz = unsafe {
                        SiftCZoneC {
                            min: *z.min.add(u as usize),
                            max: *z.max.add(u as usize),
                            nnull: *z.nnull.add(u as usize),
                            nvals: *z.nvals.add(u as usize),
                            flags: fl,
                            ..Default::default()
                        }
                    };
                    let wi = (u as usize) / 64;
                    let bit = 1u64 << (u % 64);
                    // SAFETY: `sift_ctest_zone` is a Rust FFI helper.
                    if unsafe { sift_ctest_zone(t, &uz) } {
                        // SAFETY: within `keep` and `save`.
                        unsafe { *keep.add(wi) |= save[((u - lo) as usize) / 64] & bit };
                    } else {
                        // SAFETY: within `keep`.
                        unsafe { *keep.add(wi) &= !bit };
                    }
                }
            }
        }
        if z.any_ovf {
            for u in lo..hi {
                // SAFETY: `u < nsb`.
                if (unsafe { *z.flags.add(u as usize) } & SIFT_COLZ_OVERFLOW) != 0 {
                    let wi = (u as usize) / 64;
                    let bit = 1u64 << (u % 64);
                    // SAFETY: within `keep` and `save`.
                    unsafe { *keep.add(wi) |= save[((u - lo) as usize) / 64] & bit };
                }
            }
        }
    }
    Ok(())
}

/// FFI entrypoint for `sift_cseg_prune`.
///
/// # Safety
/// `seg`, `t`, `keep`, optional `setcut`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cseg_prune(
    seg: *mut SiftColSegmentC,
    col: c_int,
    t: *const SiftCTestC,
    keep: *mut u64,
    ulo: u32,
    mut uhi: u32,
    setcut: *mut u64,
    sets: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: loads zone arrays for leaf `col`.
        let z = unsafe { &*zone_arrays_impl(seg, col)? };
        // SAFETY: `seg` and `t` are valid.
        let nsb = unsafe { (*seg).nsb };
        // SAFETY: `t` is valid and properly aligned per caller contract.
        let tr = unsafe { &*t };
        uhi = uhi.min(nsb);
        if ulo >= uhi {
            return Ok(());
        }
        let lo = (ulo / 64) * 64;
        let hi = nsb.min(uhi.div_ceil(64) * 64);
        let w0 = (lo / 64) as usize;
        let w1 = (hi as usize).div_ceil(64);
        if !z.wmin.is_null() && (tr.kind == SIFT_CT_RANGE || tr.kind == SIFT_CT_SET) {
            for w in w0..w1 {
                // SAFETY: `w < nw` in `keep` and `z.wmin/wmax/wbad`.
                unsafe {
                    if *keep.add(w) != 0
                        && ((*z.wbad.add(w / 64) >> (w % 64)) & 1) == 0
                        && (*z.wmax.add(w) < tr.lo || *z.wmin.add(w) > tr.hi)
                    {
                        *keep.add(w) = 0;
                    }
                }
            }
        }
        let mut w = w0;
        while w < w1 {
            // SAFETY: `w < w1`.
            if unsafe { *keep.add(w) } == 0 && tr.kind != SIFT_CT_NONE {
                w += 1;
                continue;
            }
            let mut e = w + 1;
            // SAFETY: `keep.add` is valid and within bounds per caller contract.
            while e < w1 && (unsafe { *keep.add(e) } != 0 || tr.kind == SIFT_CT_NONE) {
                e += 1;
            }
            // SAFETY: prunes run `[w * 64, min(nsb, e * 64))`.
            unsafe {
                prune_words(
                    seg,
                    col,
                    tr,
                    keep,
                    ulo,
                    uhi,
                    setcut,
                    z,
                    (w as u32) * 64,
                    nsb.min((e as u32) * 64),
                    sets,
                )?;
            }
            w = e;
        }
        Ok(())
    })
}
