//! Prunes segment units using zone maps, set summaries, and pre-aggregation census.
use crate::abi::bm::{LstHeaderC, SIFT_COL_FORMAT_MINMAX, SIFT_COL_FORMAT_ROWS, SIFT_COL_MAX_COLS, ZoneArraysC};
use crate::core::ctest::{
    COL_TEST_IS_NULL, COL_TEST_LUT, COL_TEST_NON_NULL, COL_TEST_NONE, COL_TEST_NOT_NULL, COL_TEST_NOT_RANGE,
    COL_TEST_NOT_SET, COL_TEST_RANGE, COL_TEST_SET, COL_TEST_STRS, SiftCTestC, sift_ctest_zone,
};
use crate::core::f1_limit;
use crate::core::store_card::SiftColZonesC;
use crate::core::{SIFT_COLZ_INLINE, SIFT_COLZ_OVERFLOW, SiftCZoneC};
use crate::pagg::read::sift_cpagg_census;
use crate::pagg::types::{SIFT_PAGG_ROLLUP_TUPLES, SiftCPaggCensusC, SiftCPaggSpecC};
use crate::seg::gorder::sub::{gord_dirent, gord_leaf};
use crate::seg::pagg::{unit_cube, unit_ecube};
use crate::seg::segment::Segment;
use crate::seg::sets::prune_sets;
use crate::seg::zone_prune::{
    Zones, kinds_exact, leaf_stats, leaf_stats_init, lst_block, lst_sample, sample_zone, zone_arrays,
};
use crate::seg::{SIFT_COL_ZONE_SAMPLE, SiftColLeafStatsC};
use crate::table::col::api::{SIFT_COLS_INT, SIFT_COLS_STR};
use core::ffi::c_int;
use core::ptr;
use sift_abi::sorted::set_meets_i64;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_simd::codec::{zone_notnull, zone_range, zone_set};
pub(crate) const PAGG_ECUBE_MINOR: i32 = 4;
pub(crate) fn gorder_chunks(seg: Segment<'_>, col: c_int, flags: u32, complete_only: bool) -> Result<f64, SiftError> {
    let ncols = seg.columns().len() as c_int;
    let mut n = 0.0f64;
    for k in 0..2 {
        let slot = col + k * ncols;
        let Some(g) = gord_leaf(seg, slot)? else {
            continue;
        };
        // SAFETY: `g` is a valid `GOrdLeafC` in `seg.mcxt`.
        let gr = unsafe { &mut *g };
        if complete_only && (gr.hdr.vtotal != 0 || gr.hdr.quant == 0) {
            continue;
        }
        for c in 0..gr.hdr.chunks {
            // SAFETY: `seg` is open and `c < gr.hdr.chunks`.
            let d = unsafe { gord_dirent(seg, gr, slot, c)? };
            if (d.pad & flags) != 0 {
                n += 1.0;
            }
        }
    }
    Ok(n)
}
unsafe fn sample_offer(zs: &mut SiftColZonesC) -> bool {
    unsafe {
        let at = zs.seen;
        zs.seen += 1;
        if !at.is_multiple_of(zs.stride) {
            return false;
        }
        if zs.n == SIFT_COL_ZONE_SAMPLE {
            let ncols = zs.ncols as usize;
            let lows = opt_slice(zs.lo, ncols);
            let highs = opt_slice(zs.hi, ncols);
            for (&lo, &hi) in lows.iter().zip(highs) {
                if !lo.is_null() {
                    for ptr in [lo, hi] {
                        let values = opt_slice_mut(ptr, zs.n as usize);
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
pub(crate) unsafe fn zone_sample(seg: Segment<'_>, zsr: &mut SiftColZonesC) -> Result<(), SiftError> {
    unsafe {
        let ncols = seg.columns().len().min(zsr.ncols as usize);
        let blk = lst_block(seg)?;
        let mut smp = [ptr::null::<i64>(); SIFT_COL_MAX_COLS];
        let mut fast = !blk.is_null();
        let zs_lo = opt_slice(zsr.lo, ncols);
        for (c, slot) in smp.iter_mut().enumerate().take(ncols) {
            if !zs_lo[c].is_null() && fast {
                *slot = lst_sample(blk, c);
                if slot.is_null() {
                    fast = false;
                }
            }
        }
        if fast {
            let ns = (&*blk.cast::<LstHeaderC>()).nsample as usize;
            for k in 0..ns {
                if !sample_offer(zsr) {
                    continue;
                }
                let dst = zsr.n as usize;
                let lo_arr = opt_slice(zsr.lo, ncols);
                let hi_arr = opt_slice(zsr.hi, ncols);
                for (c, &sp) in smp.iter().enumerate().take(ncols) {
                    if !sp.is_null() {
                        let sp_sl = opt_slice(sp, 2 * ns);
                        opt_slice_mut(lo_arr[c], dst + 1)[dst] = sp_sl[k];
                        opt_slice_mut(hi_arr[c], dst + 1)[dst] = sp_sl[ns + k];
                    }
                }
                zsr.n += 1;
            }
            zsr.units += u64::from(seg.nsb);
            return Ok(());
        }
        let mut z = [ptr::null::<ZoneArraysC>(); SIFT_COL_MAX_COLS];
        for (c, slot) in z.iter_mut().enumerate().take(ncols) {
            if !zs_lo[c].is_null() {
                *slot = zone_arrays(seg, c as i32)?;
            }
        }
        for u in 0..seg.nsb {
            if !sample_offer(zsr) {
                continue;
            }
            let dst = zsr.n as usize;
            let lo_arr = opt_slice(zsr.lo, ncols);
            let hi_arr = opt_slice(zsr.hi, ncols);
            for (c, &zp) in z.iter().enumerate().take(ncols) {
                if !zp.is_null() {
                    let (lo, hi) = sample_zone(&Zones::new(&*zp, seg.nsb as usize), u);
                    opt_slice_mut(lo_arr[c], dst + 1)[dst] = lo;
                    opt_slice_mut(hi_arr[c], dst + 1)[dst] = hi;
                }
            }
            zsr.n += 1;
        }
        zsr.units += u64::from(seg.nsb);
        Ok(())
    }
}
/* ---------- prune.c ---------- */
pub(crate) fn preagg_units(seg: Segment<'_>) -> Result<u32, SiftError> {
    let mut n = 0u32;
    for u in 0..seg.nsb {
        n += u32::from(!unit_cube(seg, u)?.is_empty() || !unit_ecube(seg, u)?.is_empty());
    }
    Ok(n)
}
pub(crate) fn pre_census(
    seg: Segment<'_>,
    spec: &SiftCPaggSpecC,
    setting: c_int,
    sample: u32,
) -> Result<SiftCPaggCensusC, SiftError> {
    let exact = kinds_exact(seg)?;
    let minmax = spec.minmax && spec.ndims > 0 && setting >= i32::from(SIFT_COL_FORMAT_MINMAX) && exact;
    let n = if sample > 0 { sample.min(seg.nsb) } else { seg.nsb };
    let mut c = SiftCPaggCensusC::default();
    for k in 0..n {
        let u = (u64::from(k) * u64::from(seg.nsb) / u64::from(n)) as u32;
        let (cube, len) = unit_cube(seg, u)?.address();
        let (ecube, elen) = unit_ecube(seg, u)?.address();
        // SAFETY: `seg.schema`, `spec`, `cube`, `ecube`, and `c` are valid.
        unsafe { sift_cpagg_census(seg.schema, spec, minmax, cube, len, ecube, elen, &mut c) };
    }
    Ok(c)
}
fn leaf_fits(seg: Segment<'_>, leaf: c_int, cap: u32) -> Result<bool, SiftError> {
    let def = &seg.columns()[leaf as usize];
    let mut ls = SiftColLeafStatsC::default();
    leaf_stats_init(&mut ls);
    leaf_stats(seg, leaf, &mut ls)?;
    if ls.nvals == ls.nnull {
        return Ok(false);
    }
    if def.store == SIFT_COLS_STR {
        return Ok(!ls.inl && ls.dict_n <= cap);
    }
    Ok(def.store == SIFT_COLS_INT && ls.has_range && (ls.max as f64) - (ls.min as f64) + 1.0 <= f64::from(cap))
}
pub(crate) fn pre_stale(
    seg: Segment<'_>,
    spec: &SiftCPaggSpecC,
    setting: c_int,
    cr: &SiftCPaggCensusC,
) -> Result<bool, SiftError> {
    if cr.odd > 0 {
        return Ok(true);
    }
    if cr.units == 0 {
        return Ok(false);
    }
    for i in 0..(spec.ndims as usize) {
        let cap = if spec.fixed { spec.max_groups } else { spec.max_groups.min(32) };
        if !spec.dim[i].cal && cr.dim[i] == 0 && leaf_fits(seg, c_int::from(spec.dim[i].leaf), cap)? {
            return Ok(true);
        }
    }
    if setting >= PAGG_ECUBE_MINOR {
        let rcap = f1_limit(c"rollup_tuples", SIFT_PAGG_ROLLUP_TUPLES as i64) as u32;
        for r in 0..(spec.nrollups as usize) {
            let rows = spec.rollup[r].list < 0;
            if rows && (setting < i32::from(SIFT_COL_FORMAT_ROWS) || !kinds_exact(seg)?) {
                continue;
            }
            let mut fits = spec.rfixed || rows || i32::from(seg.entry.format) < PAGG_ECUBE_MINOR;
            if spec.rfixed || rows {
                for d in 0..(spec.rollup[r].ndims as usize) {
                    if !fits {
                        break;
                    }
                    fits = leaf_fits(seg, c_int::from(spec.rollup[r].dim[d]), rcap)?;
                }
            }
            if cr.roll[r] == 0 && fits {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
#[allow(clippy::too_many_arguments)]
unsafe fn prune_notnull_and_sets(
    seg: Segment<'_>,
    col: c_int,
    z: &Zones<'_>,
    t: &SiftCTestC,
    keep: &mut [u64],
    lo: u32,
    hi: u32,
    ulo: u32,
    uhi: u32,
    sets: bool,
    setcut: &mut [u64],
) -> Result<(), SiftError> {
    let units = lo as usize..hi as usize;
    let words = &mut keep[lo as usize / 64..];
    zone_notnull(&z.nnull[units.clone()], &z.nvals[units.clone()], words);
    if t.fold_valid && !z.set.is_empty() {
        zone_set(&z.set[units], &t.fold, words);
    }
    if sets {
        // SAFETY: `t` is valid per caller.
        unsafe { prune_sets(seg, col, t, keep, ulo.max(lo), uhi.min(hi), setcut)? };
    }
    Ok(())
}
#[allow(clippy::too_many_arguments)]
unsafe fn prune_words(
    seg: Segment<'_>,
    col: c_int,
    t: &SiftCTestC,
    keep: &mut [u64],
    ulo: u32,
    uhi: u32,
    setcut: &mut [u64],
    z: &Zones<'_>,
    lo: u32,
    hi: u32,
    sets: bool,
) -> Result<(), SiftError> {
    let units = lo as usize..hi as usize;
    let nw = units.len().div_ceil(64);
    let start = lo as usize / 64;
    let save = if z.any_ovf || z.any_inl { Some(keep[start..start + nw].to_vec()) } else { None };
    match t.kind {
        COL_TEST_NONE => {
            keep[start..start + nw].fill(0);
        }
        COL_TEST_SET | COL_TEST_RANGE => {
            let mut tmp = vec![0u64; nw];
            zone_range(&z.min[units.clone()], &z.max[units], t.lo, t.hi, &mut tmp);
            for (word, &mask) in keep[start..start + nw].iter_mut().zip(&tmp) {
                *word &= mask;
            }
            if t.kind == COL_TEST_SET {
                // SAFETY: `t.set` holds `t.nset` sorted keys when `t.kind == COL_TEST_SET`.
                let set_slice = unsafe { opt_slice(t.set, t.nset as usize) };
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
            // SAFETY: `t` is valid per caller.
            unsafe { prune_notnull_and_sets(seg, col, z, t, keep, lo, hi, ulo, uhi, sets, setcut)? };
        }
        COL_TEST_LUT => {
            // SAFETY: `t` is valid per caller.
            unsafe { prune_notnull_and_sets(seg, col, z, t, keep, lo, hi, ulo, uhi, sets, setcut)? };
        }
        COL_TEST_NON_NULL | COL_TEST_NOT_NULL | COL_TEST_NOT_SET | COL_TEST_STRS => {
            zone_notnull(&z.nnull[units.clone()], &z.nvals[units], &mut keep[start..]);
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
                if (nn < nv && z.min[u as usize] >= t.lo && z.max[u as usize] <= t.hi) || nn == nv {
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
                    // SAFETY: `t` and `uz` are valid.
                    if unsafe { sift_ctest_zone(t, &uz) } {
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
pub(crate) unsafe fn prune_units(
    seg: Segment<'_>,
    col: c_int,
    tr: &SiftCTestC,
    keep: &mut [u64],
    units: core::ops::Range<u32>,
    setcut: &mut [u64],
    sets: bool,
) -> Result<(), SiftError> {
    let z_ptr = zone_arrays(seg, col)?;
    let nsb = seg.nsb;
    let (ulo, uhi) = (units.start, units.end.min(nsb));
    if ulo >= uhi {
        return Ok(());
    }
    let lo = (ulo / 64) * 64;
    let hi = nsb.min(uhi.div_ceil(64) * 64);
    let w0 = (lo / 64) as usize;
    let w1 = (hi as usize).div_ceil(64);
    // SAFETY: `z_ptr` is valid for `seg`'s lifetime; word summaries cover `w1` words when non-null.
    unsafe {
        let z = &*z_ptr;
        if !z.wmin.is_null() && (tr.kind == COL_TEST_RANGE || tr.kind == COL_TEST_SET) {
            let wmin = opt_slice(z.wmin, w1);
            let wmax = opt_slice(z.wmax, w1);
            let wbad = opt_slice(z.wbad, w1.div_ceil(64));
            for w in w0..w1 {
                if keep[w] != 0 && ((wbad[w / 64] >> (w % 64)) & 1) == 0 && (wmax[w] < tr.lo || wmin[w] > tr.hi) {
                    keep[w] = 0;
                }
            }
        }
        let zones = Zones::new(z, nsb as usize);
        let mut w = w0;
        loop {
            if w >= w1 {
                break;
            }
            if keep[w] == 0 && tr.kind != COL_TEST_NONE {
                w += 1;
                continue;
            }
            let e = w + 1 + keep[w + 1..w1].iter().take_while(|&&kv| kv != 0 || tr.kind == COL_TEST_NONE).count();
            prune_words(seg, col, tr, keep, ulo, uhi, setcut, &zones, (w as u32) * 64, nsb.min((e as u32) * 64), sets)?;
            w = e;
        }
    }
    Ok(())
}
