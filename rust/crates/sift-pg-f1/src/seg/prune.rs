//! Format 1 segment zone sampling and zone-based unit pruning (`seg/prune.c` + tail of `seg/zone.c`).

use crate::seg::pagg::cseg_cube_impl;
use core::ffi::c_int;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::bm::{
    LstHeaderC, SIFT_COL_FORMAT_MINMAX, SIFT_COL_FORMAT_ROWS, SIFT_COL_MAX_COLS, ZoneArraysC,
};
use crate::core::ctest::{
    COL_TEST_IS_NULL, COL_TEST_LUT, COL_TEST_NON_NULL, COL_TEST_NONE, COL_TEST_NOT_NULL,
    COL_TEST_NOT_RANGE, COL_TEST_NOT_SET, COL_TEST_RANGE, COL_TEST_SET, COL_TEST_STRS, SiftCTestC,
    sift_ctest_zone,
};
use crate::core::f1_limit;
use crate::core::store_card::SiftColZonesC;
use crate::core::{SIFT_COLZ_INLINE, SIFT_COLZ_OVERFLOW, SiftCZoneC};
use crate::pagg::read::sift_cpagg_census;
use crate::pagg::types::{SIFT_PAGG_ROLLUP_TUPLES, SiftCPaggCensusC, SiftCPaggSpecC};
use crate::seg::gorder::sub::seg_gord_dirent_impl;
use crate::seg::gorder::sub::seg_gord_leaf_impl;
use crate::seg::sets::cseg_prune_sets_impl;
use crate::seg::zone_prune::{
    cseg_kinds_exact_impl, cseg_leaf_stats_impl, lst_block, lst_sample, sample_zone,
    sift_col_leaf_stats_init, zone_arrays_impl,
};
use crate::seg::{
    SIFT_COL_ZONE_SAMPLE, SiftColLeafStatsC, SiftColSegmentC, sift_r3_colk_zone_notnull,
    sift_r3_colk_zone_range, sift_r3_colk_zone_set, sift_r3_cseg_ecube,
};
use crate::table::col::api::{SIFT_COLS_INT, SIFT_COLS_STR};

pub(crate) const PAGG_ECUBE_MINOR: i32 = 4;

/// FFI entrypoint for `sift_cseg_gorder_chunks`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_gorder_chunks(
    seg: *mut SiftColSegmentC,
    col: c_int,
    flags: u32,
    complete_only: bool,
    out: &mut f64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let ncols = (*(*seg).schema).ncols;
            let mut n = 0.0f64;
            for k in 0..2 {
                let slot = col + k * ncols;
                let Some(g) = seg_gord_leaf_impl(seg, slot)? else {
                    continue;
                };
                let gr = &*g;
                if complete_only && (gr.hdr.vtotal != 0 || gr.hdr.quant == 0) {
                    continue;
                }
                for c in 0..gr.hdr.chunks {
                    let d = seg_gord_dirent_impl(seg, g, slot, c)?;
                    if (d.pad & flags) != 0 {
                        n += 1.0;
                    }
                }
            }
            *out = n;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

fn sample_offer(zs: &mut SiftColZonesC) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let at = zs.seen;
        zs.seen += 1;
        if !at.is_multiple_of(zs.stride) {
            return false;
        }
        if zs.n == SIFT_COL_ZONE_SAMPLE {
            for (c, &lo) in sift_pg_base::guard::opt_slice(zs.lo, zs.ncols as usize)
                .iter()
                .enumerate()
            {
                let hi = *zs.hi.add(c);
                if !lo.is_null() {
                    for k in 0..((SIFT_COL_ZONE_SAMPLE as usize) / 2) {
                        *lo.add(k) = *lo.add(2 * k);
                        *hi.add(k) = *hi.add(2 * k);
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
}

/// # Safety
/// `seg`, `zs`, and `err` must be valid pointers.
pub unsafe fn sift_rs_cseg_zone_sample(
    seg: *mut SiftColSegmentC,
    zs: *mut SiftColZonesC,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (s, zsr) = (&*seg, &mut *zs);
        let ncols = ((*s.schema).ncols as usize).min(zsr.ncols as usize);
        let blk = lst_block(seg)?;
        let mut smp = [ptr::null::<i64>(); SIFT_COL_MAX_COLS];
        let mut fast = !blk.is_null();
        for (c, slot) in smp.iter_mut().enumerate().take(ncols) {
            if !(*zsr.lo.add(c)).is_null() && fast {
                *slot = lst_sample(blk, c);
                if slot.is_null() {
                    fast = false;
                }
            }
        }
        if fast {
            let ns = (*blk.cast::<LstHeaderC>()).nsample as usize;
            for k in 0..ns {
                if !sample_offer(zsr) {
                    continue;
                }
                let dst = zsr.n as usize;
                for (c, &sp) in smp.iter().enumerate().take(ncols) {
                    if !sp.is_null() {
                        *(*zsr.lo.add(c)).add(dst) = *sp.add(k);
                        *(*zsr.hi.add(c)).add(dst) = *sp.add(ns + k);
                    }
                }
                zsr.n += 1;
            }
            zsr.units += u64::from(s.nsb);
            return Ok(());
        }
        let mut z = [ptr::null::<ZoneArraysC>(); SIFT_COL_MAX_COLS];
        for (c, slot) in z.iter_mut().enumerate().take(ncols) {
            if !(*zsr.lo.add(c)).is_null() {
                *slot = zone_arrays_impl(seg, c as c_int)?;
            }
        }
        for u in 0..s.nsb {
            if !sample_offer(zsr) {
                continue;
            }
            let dst = zsr.n as usize;
            for (c, &zp) in z.iter().enumerate().take(ncols) {
                if !zp.is_null() {
                    let (lo, hi) = sample_zone(&*zp, u);

                    *(*zsr.lo.add(c)).add(dst) = lo;
                    *(*zsr.hi.add(c)).add(dst) = hi;
                }
            }
            zsr.n += 1;
        }
        zsr.units += u64::from(s.nsb);
        Ok(())
    }
}

/* ---------- prune.c ---------- */

/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_cseg_preagg_units(
    seg: *mut SiftColSegmentC,
    out: &mut u32,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nsb = (*seg).nsb;
        let mut n = 0u32;
        for u in 0..nsb {
            let mut len = 0u32;
            let c = cseg_cube_impl(seg, u, &mut len)?;
            if !c.is_null() {
                n += 1;
                continue;
            }
            let mut ec = ptr::null();
            sift_r3_cseg_ecube(seg, u, &mut len, &mut ec)?;
            if !ec.is_null() {
                n += 1;
            }
        }
        *out = n;
        Ok(())
    }
}

/// # Safety
/// `seg`, `spec`, `c`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_cseg_pre_census(
    seg: *mut SiftColSegmentC,
    spec: *const SiftCPaggSpecC,
    setting: c_int,
    sample: u32,
    c: *mut SiftCPaggCensusC,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (s, sp) = (&*seg, &*spec);
        let exact = cseg_kinds_exact_impl(seg)?;
        let minmax =
            sp.minmax && sp.ndims > 0 && setting >= i32::from(SIFT_COL_FORMAT_MINMAX) && exact;
        let n = if sample > 0 { sample.min(s.nsb) } else { s.nsb };
        ptr::write_bytes(c, 0, 1);
        for k in 0..n {
            let u = (u64::from(k) * u64::from(s.nsb) / u64::from(n)) as u32;
            let mut len = 0u32;
            let mut elen = 0u32;
            let mut ecube = ptr::null();
            let cube = cseg_cube_impl(seg, u, &mut len)?;
            sift_r3_cseg_ecube(seg, u, &mut elen, &mut ecube)?;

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
        Ok(())
    }
}

unsafe fn leaf_fits(seg: *mut SiftColSegmentC, leaf: c_int, cap: u32) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let def = &*(*(*seg).schema).cols.add(leaf as usize);
        let mut ls = SiftColLeafStatsC::default();
        sift_col_leaf_stats_init(&mut ls);
        cseg_leaf_stats_impl(seg, leaf, &mut ls)?;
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
}

/// # Safety
/// `seg`, `spec`, `c`, `out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_cseg_pre_stale(
    seg: *mut SiftColSegmentC,
    spec: *const SiftCPaggSpecC,
    setting: c_int,
    c: *const SiftCPaggCensusC,
    out: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (s, sp, cr) = (&*seg, &*spec, &*c);
        if cr.odd > 0 {
            *out = true;
            return Ok(());
        }
        if cr.units == 0 {
            *out = false;
            return Ok(());
        }
        for i in 0..(sp.ndims as usize) {
            let cap = if sp.fixed {
                sp.max_groups
            } else {
                sp.max_groups.min(32)
            };
            if !sp.dim[i].cal && cr.dim[i] == 0 && leaf_fits(seg, c_int::from(sp.dim[i].leaf), cap)?
            {
                *out = true;
                return Ok(());
            }
        }
        if setting >= PAGG_ECUBE_MINOR {
            let rcap = f1_limit(c"rollup_tuples", SIFT_PAGG_ROLLUP_TUPLES as i64) as u32;
            for r in 0..(sp.nrollups as usize) {
                let rows = sp.rollup[r].list < 0;
                if rows
                    && (setting < i32::from(SIFT_COL_FORMAT_ROWS) || !cseg_kinds_exact_impl(seg)?)
                {
                    continue;
                }
                let mut fits = sp.rfixed || rows || i32::from(s.entry.format) < PAGG_ECUBE_MINOR;
                if sp.rfixed || rows {
                    for d in 0..(sp.rollup[r].ndims as usize) {
                        if !fits {
                            break;
                        }
                        fits = leaf_fits(seg, c_int::from(sp.rollup[r].dim[d]), rcap)?;
                    }
                }
                if cr.roll[r] == 0 && fits {
                    *out = true;
                    return Ok(());
                }
            }
        }
        *out = false;
        Ok(())
    }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_r3_colk_zone_notnull(z.nnull.add(lo as usize), z.nvals.add(lo as usize), n, kw);
        if t.fold_valid && !z.set.is_null() {
            sift_r3_colk_zone_set(z.set.add(lo as usize), n, t.fold.as_ptr(), kw);
        }

        if sets {
            cseg_prune_sets_impl(seg, col, t, keep, ulo.max(lo), uhi.min(hi), setcut)?;
        }
        Ok(())
    }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let n = hi - lo;
        let nw = (n as usize).div_ceil(64);
        let kw = keep.add((lo as usize) / 64);
        let mut tmp = vec![0u64; nw.div_ceil(8) * 8 + 8];
        let save = if z.any_ovf || z.any_inl {
            Some(core::slice::from_raw_parts(kw, nw).to_vec())
        } else {
            None
        };

        match t.kind {
            COL_TEST_NONE => {
                ptr::write_bytes(kw, 0, nw);
            }
            COL_TEST_SET | COL_TEST_RANGE => {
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

                if t.kind == COL_TEST_SET {
                    let set_slice = core::slice::from_raw_parts(t.set, t.nset as usize);
                    for u in lo..hi {
                        let wi = (u as usize) / 64;
                        let bit = 1u64 << (u % 64);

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

                prune_notnull_and_sets(
                    seg, col, z, t, keep, lo, hi, n, ulo, uhi, sets, setcut, kw,
                )?;
            }
            COL_TEST_LUT => {
                prune_notnull_and_sets(
                    seg, col, z, t, keep, lo, hi, n, ulo, uhi, sets, setcut, kw,
                )?;
            }
            COL_TEST_NON_NULL | COL_TEST_NOT_NULL | COL_TEST_NOT_SET | COL_TEST_STRS => {
                sift_r3_colk_zone_notnull(
                    z.nnull.add(lo as usize),
                    z.nvals.add(lo as usize),
                    n,
                    kw,
                );
            }
            COL_TEST_IS_NULL => {
                for u in lo..hi {
                    if *z.nnull.add(u as usize) == 0 {
                        *keep.add((u as usize) / 64) &= !(1u64 << (u % 64));
                    }
                }
            }
            COL_TEST_NOT_RANGE => {
                for u in lo..hi {
                    let nn = *z.nnull.add(u as usize);
                    let nv = *z.nvals.add(u as usize);
                    if (nn < nv && *z.min.add(u as usize) >= t.lo && *z.max.add(u as usize) <= t.hi)
                        || nn == nv
                    {
                        *keep.add((u as usize) / 64) &= !(1u64 << (u % 64));
                    }
                }
            }
            _ => {}
        }

        if let Some(save) = save {
            if z.any_inl {
                for u in lo..hi {
                    let fl = *z.flags.add(u as usize);
                    if (fl & SIFT_COLZ_INLINE) != 0 {
                        let uz = SiftCZoneC {
                            min: *z.min.add(u as usize),
                            max: *z.max.add(u as usize),
                            nnull: *z.nnull.add(u as usize),
                            nvals: *z.nvals.add(u as usize),
                            flags: fl,
                            ..Default::default()
                        };
                        let wi = (u as usize) / 64;
                        let bit = 1u64 << (u % 64);
                        if sift_ctest_zone(t, &uz) {
                            *keep.add(wi) |= save[((u - lo) as usize) / 64] & bit;
                        } else {
                            *keep.add(wi) &= !bit;
                        }
                    }
                }
            }
            if z.any_ovf {
                for u in lo..hi {
                    if ((*z.flags.add(u as usize)) & SIFT_COLZ_OVERFLOW) != 0 {
                        let wi = (u as usize) / 64;
                        let bit = 1u64 << (u % 64);
                        *keep.add(wi) |= save[((u - lo) as usize) / 64] & bit;
                    }
                }
            }
        }
        Ok(())
    }
}

/// FFI entrypoint for `sift_cseg_prune`.
///
/// # Safety
/// `seg`, `t`, `keep`, optional `setcut`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_cseg_prune(
    seg: *mut SiftColSegmentC,
    col: c_int,
    t: *const SiftCTestC,
    keep: *mut u64,
    ulo: u32,
    mut uhi: u32,
    setcut: *mut u64,
    sets: bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let z = &*zone_arrays_impl(seg, col)?;
        let (nsb, tr) = ((*seg).nsb, &*t);
        uhi = uhi.min(nsb);
        if ulo >= uhi {
            return Ok(());
        }
        let lo = (ulo / 64) * 64;
        let hi = nsb.min(uhi.div_ceil(64) * 64);
        let w0 = (lo / 64) as usize;
        let w1 = (hi as usize).div_ceil(64);
        if !z.wmin.is_null() && (tr.kind == COL_TEST_RANGE || tr.kind == COL_TEST_SET) {
            for w in w0..w1 {
                if *keep.add(w) != 0
                    && ((*z.wbad.add(w / 64) >> (w % 64)) & 1) == 0
                    && (*z.wmax.add(w) < tr.lo || *z.wmin.add(w) > tr.hi)
                {
                    *keep.add(w) = 0;
                }
            }
        }
        let mut w = w0;
        while w < w1 {
            if *keep.add(w) == 0 && tr.kind != COL_TEST_NONE {
                w += 1;
                continue;
            }
            let mut e = w + 1;
            while e < w1 && (*keep.add(e) != 0 || tr.kind == COL_TEST_NONE) {
                e += 1;
            }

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

            w = e;
        }
        Ok(())
    }
}
