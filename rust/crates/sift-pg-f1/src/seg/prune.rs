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
use crate::pagg::read::{SiftCpaggCensusArgs, sift_cpagg_census};
use crate::pagg::types::{SIFT_PAGG_ROLLUP_TUPLES, SiftCPaggCensusC, SiftCPaggSpecC};
use crate::seg::gorder::sub::{seg_gord_dirent_impl, seg_gord_leaf_impl};
use crate::seg::pagg::cseg_cube_impl;
use crate::seg::sets::cseg_prune_sets_impl;
use crate::seg::zone_prune::{
    Zones, cseg_kinds_exact_impl, cseg_leaf_stats_impl, lst_block, lst_sample, sample_zone,
    sift_col_leaf_stats_init, zone_arrays_impl,
};
use crate::seg::{
    SIFT_COL_ZONE_SAMPLE, SiftColLeafStatsC, SiftColSegmentC, sift_r3_colk_zone_notnull,
    sift_r3_colk_zone_range, sift_r3_colk_zone_set, sift_r3_cseg_ecube,
};
use crate::table::col::api::{SIFT_COLS_INT, SIFT_COLS_STR};
use core::ffi::c_int;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub(crate) const PAGG_ECUBE_MINOR: i32 = 4;
pub unsafe fn sift_rs_cseg_gorder_chunks(
    seg: *mut SiftColSegmentC,
    col: c_int,
    flags: u32,
    complete_only: bool,
    out: &mut f64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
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
    unsafe {
        let at = zs.seen;
        zs.seen += 1;
        if !at.is_multiple_of(zs.stride) {
            return false;
        }
        if zs.n == SIFT_COL_ZONE_SAMPLE {
            let ncols = zs.ncols as usize;
            let lows = sift_pg_base::guard::opt_slice(zs.lo, ncols);
            let highs = sift_pg_base::guard::opt_slice(zs.hi, ncols);
            for (&lo, &hi) in lows.iter().zip(highs) {
                if !lo.is_null() {
                    for ptr in [lo, hi] {
                        let values = core::slice::from_raw_parts_mut(ptr, zs.n as usize);
                        for k in 0..values.len() / 2 {
                            values[k] = values[2 * k];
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
}
pub unsafe fn sift_rs_cseg_zone_sample(
    seg: *mut SiftColSegmentC,
    zs: *mut SiftColZonesC,
) -> Result<(), SiftError> {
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
                *slot = zone_arrays_impl(seg, c as i32)?;
            }
        }
        for u in 0..s.nsb {
            if !sample_offer(zsr) {
                continue;
            }
            let dst = zsr.n as usize;
            for (c, &zp) in z.iter().enumerate().take(ncols) {
                if !zp.is_null() {
                    let (lo, hi) = sample_zone(&Zones::new(&*zp, s.nsb as usize), u);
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
pub(crate) unsafe fn sift_rs_cseg_preagg_units(
    seg: *mut SiftColSegmentC,
    out: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let (nsb, mut n) = ((*seg).nsb, 0u32);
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
pub(crate) unsafe fn sift_rs_cseg_pre_census(
    seg: *mut SiftColSegmentC,
    spec: *const SiftCPaggSpecC,
    setting: c_int,
    sample: u32,
    c: *mut SiftCPaggCensusC,
) -> Result<(), SiftError> {
    unsafe {
        let (s, sp) = (&*seg, &*spec);
        let exact = cseg_kinds_exact_impl(seg)?;
        let minmax =
            sp.minmax && sp.ndims > 0 && setting >= i32::from(SIFT_COL_FORMAT_MINMAX) && exact;
        let n = if sample > 0 { sample.min(s.nsb) } else { s.nsb };
        ptr::write_bytes(c, 0, 1);
        for k in 0..n {
            let u = (u64::from(k) * u64::from(s.nsb) / u64::from(n)) as u32;
            let (mut len, mut elen, mut ecube) = (0u32, 0u32, ptr::null());
            let cube = cseg_cube_impl(seg, u, &mut len)?;
            sift_r3_cseg_ecube(seg, u, &mut elen, &mut ecube)?;
            sift_cpagg_census(SiftCpaggCensusArgs {
                s: s.schema,
                spec,
                minmax,
                blob: cube,
                len: if cube.is_null() { 0 } else { len },
                eblob: ecube,
                elen: if ecube.is_null() { 0 } else { elen },
                c,
            });
        }
        Ok(())
    }
}
unsafe fn leaf_fits(seg: *mut SiftColSegmentC, leaf: c_int, cap: u32) -> Result<bool, SiftError> {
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
pub(crate) unsafe fn sift_rs_cseg_pre_stale(
    seg: *mut SiftColSegmentC,
    spec: &SiftCPaggSpecC,
    setting: c_int,
    c: *const SiftCPaggCensusC,
    out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (s, sp, cr) = (&*seg, spec, &*c);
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
struct PruneNotnullAndSetsArgs<'a0, 'a1, 'a2, 'a3> {
    seg: *mut SiftColSegmentC,
    col: c_int,
    z: &'a0 Zones<'a1>,
    t: &'a2 SiftCTestC,
    keep: &'a3 mut [u64],
    lo: u32,
    hi: u32,
    n: u32,
    ulo: u32,
    uhi: u32,
    sets: bool,
    setcut: *mut u64,
}
unsafe fn prune_notnull_and_sets(
    PruneNotnullAndSetsArgs {
        seg,
        col,
        z,
        t,
        keep,
        lo,
        hi,
        n,
        ulo,
        uhi,
        sets,
        setcut,
    }: PruneNotnullAndSetsArgs<'_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let kw = keep[lo as usize / 64..].as_mut_ptr();
        sift_r3_colk_zone_notnull(
            z.nnull[lo as usize..].as_ptr(),
            z.nvals[lo as usize..].as_ptr(),
            n,
            kw,
        );
        if t.fold_valid && !z.set.is_empty() {
            sift_r3_colk_zone_set(z.set[lo as usize..].as_ptr(), n, t.fold.as_ptr(), kw);
        }
        if sets {
            cseg_prune_sets_impl(
                seg,
                col,
                t,
                keep.as_mut_ptr(),
                ulo.max(lo),
                uhi.min(hi),
                setcut,
            )?;
        }
        Ok(())
    }
}
struct PruneWordsArgs<'a0, 'a1, 'a2, 'a3> {
    seg: *mut SiftColSegmentC,
    col: c_int,
    t: &'a0 SiftCTestC,
    keep: &'a1 mut [u64],
    ulo: u32,
    uhi: u32,
    setcut: *mut u64,
    z: &'a2 Zones<'a3>,
    lo: u32,
    hi: u32,
    sets: bool,
}
unsafe fn prune_words(
    PruneWordsArgs {
        seg,
        col,
        t,
        keep,
        ulo,
        uhi,
        setcut,
        z,
        lo,
        hi,
        sets,
    }: PruneWordsArgs<'_, '_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let n = hi - lo;
        let nw = (n as usize).div_ceil(64);
        let start = lo as usize / 64;
        let mut tmp = vec![0u64; nw.div_ceil(8) * 8 + 8];
        let save = if z.any_ovf || z.any_inl {
            Some(keep[start..start + nw].to_vec())
        } else {
            None
        };
        match t.kind {
            COL_TEST_NONE => {
                keep[start..start + nw].fill(0);
            }
            COL_TEST_SET | COL_TEST_RANGE => {
                sift_r3_colk_zone_range(
                    z.min[lo as usize..].as_ptr(),
                    z.max[lo as usize..].as_ptr(),
                    n,
                    t.lo,
                    t.hi,
                    tmp.as_mut_ptr(),
                );
                for (word, &mask) in keep[start..start + nw].iter_mut().zip(&tmp) {
                    *word &= mask;
                }
                if t.kind == COL_TEST_SET {
                    let set_slice = core::slice::from_raw_parts(t.set, t.nset as usize);
                    for u in lo..hi {
                        let wi = (u as usize) / 64;
                        let bit = 1u64 << (u % 64);
                        if (keep[wi] & bit) != 0
                            && z.nnull[u as usize] < z.nvals[u as usize]
                            && !set_meets_i64(set_slice, z.min[u as usize], z.max[u as usize])
                        {
                            keep[wi] &= !bit;
                        }
                    }
                }
                prune_notnull_and_sets(PruneNotnullAndSetsArgs {
                    seg,
                    col,
                    z,
                    t,
                    keep,
                    lo,
                    hi,
                    n,
                    ulo,
                    uhi,
                    sets,
                    setcut,
                })?;
            }
            COL_TEST_LUT => {
                prune_notnull_and_sets(PruneNotnullAndSetsArgs {
                    seg,
                    col,
                    z,
                    t,
                    keep,
                    lo,
                    hi,
                    n,
                    ulo,
                    uhi,
                    sets,
                    setcut,
                })?;
            }
            COL_TEST_NON_NULL | COL_TEST_NOT_NULL | COL_TEST_NOT_SET | COL_TEST_STRS => {
                sift_r3_colk_zone_notnull(
                    z.nnull[lo as usize..].as_ptr(),
                    z.nvals[lo as usize..].as_ptr(),
                    n,
                    keep[start..].as_mut_ptr(),
                );
            }
            COL_TEST_IS_NULL => {
                for u in lo..hi {
                    if z.nnull[u as usize] == 0 {
                        keep[u as usize / 64] &= !(1u64 << (u % 64));
                    }
                }
            }
            COL_TEST_NOT_RANGE => {
                for u in lo..hi {
                    let nn = z.nnull[u as usize];
                    let nv = z.nvals[u as usize];
                    if (nn < nv && z.min[u as usize] >= t.lo && z.max[u as usize] <= t.hi)
                        || nn == nv
                    {
                        keep[u as usize / 64] &= !(1u64 << (u % 64));
                    }
                }
            }
            _ => {}
        }
        if let Some(save) = save {
            if z.any_inl {
                for u in lo..hi {
                    let fl = z.flags[u as usize];
                    if (fl & SIFT_COLZ_INLINE) != 0 {
                        let uz = SiftCZoneC {
                            min: z.min[u as usize],
                            max: z.max[u as usize],
                            nnull: z.nnull[u as usize],
                            nvals: z.nvals[u as usize],
                            flags: fl,
                            ..Default::default()
                        };
                        let wi = (u as usize) / 64;
                        let bit = 1u64 << (u % 64);
                        if sift_ctest_zone(t, &uz) {
                            keep[wi] |= save[((u - lo) as usize) / 64] & bit;
                        } else {
                            keep[wi] &= !bit;
                        }
                    }
                }
            }
            if z.any_ovf {
                for u in lo..hi {
                    if ((z.flags[u as usize]) & SIFT_COLZ_OVERFLOW) != 0 {
                        let wi = (u as usize) / 64;
                        let bit = 1u64 << (u % 64);
                        keep[wi] |= save[((u - lo) as usize) / 64] & bit;
                    }
                }
            }
        }
        Ok(())
    }
}
pub(crate) struct SiftRsCsegPruneArgs<'a0> {
    pub(crate) seg: *mut SiftColSegmentC,
    pub(crate) col: c_int,
    pub(crate) tr: &'a0 SiftCTestC,
    pub(crate) keep: *mut u64,
    pub(crate) ulo: u32,
    pub(crate) uhi: u32,
    pub(crate) setcut: *mut u64,
    pub(crate) sets: bool,
}
pub(crate) unsafe fn sift_rs_cseg_prune(
    SiftRsCsegPruneArgs {
        seg,
        col,
        tr,
        keep,
        ulo,
        mut uhi,
        setcut,
        sets,
    }: SiftRsCsegPruneArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let z = &*zone_arrays_impl(seg, col)?;
        let nsb = (*seg).nsb;
        uhi = uhi.min(nsb);
        if ulo >= uhi {
            return Ok(());
        }
        let lo = (ulo / 64) * 64;
        let hi = nsb.min(uhi.div_ceil(64) * 64);
        let w0 = (lo / 64) as usize;
        let w1 = (hi as usize).div_ceil(64);
        let keep = core::slice::from_raw_parts_mut(keep, w1);
        if !z.wmin.is_null() && (tr.kind == COL_TEST_RANGE || tr.kind == COL_TEST_SET) {
            let wmin = core::slice::from_raw_parts(z.wmin, w1);
            let wmax = core::slice::from_raw_parts(z.wmax, w1);
            let wbad = core::slice::from_raw_parts(z.wbad, w1.div_ceil(64));
            for w in w0..w1 {
                if keep[w] != 0
                    && ((wbad[w / 64] >> (w % 64)) & 1) == 0
                    && (wmax[w] < tr.lo || wmin[w] > tr.hi)
                {
                    keep[w] = 0;
                }
            }
        }
        let zones = Zones::new(z, nsb as usize);
        let mut w = w0;
        while w < w1 {
            if keep[w] == 0 && tr.kind != COL_TEST_NONE {
                w += 1;
                continue;
            }
            let mut e = w + 1;
            while e < w1 && (keep[e] != 0 || tr.kind == COL_TEST_NONE) {
                e += 1;
            }
            prune_words(PruneWordsArgs {
                seg,
                col,
                t: tr,
                keep,
                ulo,
                uhi,
                setcut,
                z: &zones,
                lo: (w as u32) * 64,
                hi: nsb.min((e as u32) * 64),
                sets,
            })?;
            w = e;
        }
        Ok(())
    }
}
