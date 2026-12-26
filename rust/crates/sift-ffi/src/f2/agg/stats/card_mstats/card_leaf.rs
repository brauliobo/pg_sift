//! Rust migration of `src/col/f2/agg/card.c` (part 2):
//! unheld exception sampling, lazy per-column zone folding, histogram synthesis,
//! `hydrate_chosen`, and `sift_f2_card_ensure_col`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CSiftCardZone;
use sift_abi::format::{
    SIFT_ZONE_FLOAT, SIFT_ZONE_KEY_ALL_ABSENT, SIFT_ZONE_KEY_ALL_PRESENT, SIFT_ZONE_NONE,
};
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_f2_agg::card_fold::scale_card_leaf_counts;

use super::CSiftColCardStats;
use super::card::{
    CF2CardPart, CF2CardView, CSiftPlanSnapshot, CardPart, CardSample, SIFT_AGG_CARD_PARTS,
    card_open_part, choose_parts,
};
use crate::agg_plan_ffi::cost::SiftCardStatsView;
use crate::f2_part_l0_ffi::zone_verdict::SiftZone;
use crate::f2e_f2agg_ffi::card_shm::card_shm_update_col_impl;
use crate::f2e_f2agg_ffi::colstat::CRelFileLocator;
use crate::f2e_f2agg_ffi::scan_fill_ffi::pg_scan_host::{
    CF2ScanRelMeta, mcxt_cur, mcxt_switch, pg_rel_close, pg_rel_open, sift_f2e_pg_part_read_sec,
    sift_host_pg_mcxt_create_small, sift_host_pg_mcxt_delete, sift_pg_card_op,
    sift_pg_scan_rel_meta,
};
use crate::f2e_f2agg_ffi::{host_alloc_in, part_hdr_dims, sec_len};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2as_ffi::{err_failed, err_status};

#[allow(unused_imports)]
use crate::abi::consts::SIFT_CSTAT_HAS_RANGE;
use crate::f2::agg::consts::SIFT_CARD_HIST_BUCKETS;
const SIFT_CSTAT_HAS_KEY_PRESENT: u16 = 1 << 2;
use crate::f2::agg::consts::SIFT_CSTAT_HAS_HIST;
const SIFT_CSTAT_SAMPLED: u16 = 1 << 6;
const SIFT_CSTAT_KEY_LEAF: u16 = 1 << 8;
const SIFT_CZONE_KEY_NONE: u8 = 1;
const SIFT_CZONE_KEY_ALL: u8 = 2;
#[allow(unused_imports)]
use crate::f2::consts::SEC_ZONES;

#[inline]
unsafe fn col_leaf(p: &CardPart, ncols: usize, col: u16) -> c_int {
    for leaf in 0..ncols {
        // SAFETY: `p.phys` covers `ncols` when non-null.
        let pc = if p.phys.is_null() {
            leaf as c_int
        } else {
            c_int::from(unsafe { *p.phys.add(leaf) })
        };
        if pc == c_int::from(col) {
            return leaf as c_int;
        }
    }
    -1
}

pub(super) unsafe fn sample_unheld(
    index: *mut c_void,
    parts: &[CardPart],
    at: &[CardSample],
    ncols: usize,
    unheld: &mut [f64],
    err: *mut SiftErrBuf,
) {
    // SAFETY: `parts` and `at` satisfy sample invariants.
    unsafe {
        for s in at {
            let p = &parts[s.part];
            let mut matched_cols = Vec::new();
            let mut matched_leaves = Vec::new();
            let mut matched_entries = Vec::new();
            for i in 0..(p.nexc as usize) {
                let e = &*p.exc.add(i);
                if e.granule != s.g {
                    continue;
                }
                let leaf = col_leaf(p, ncols, e.col);
                if leaf >= 0 {
                    matched_cols.push(e.col);
                    matched_leaves.push(leaf as usize);
                    matched_entries.push(e.n_entries);
                }
            }
            if matched_cols.is_empty() {
                continue;
            }
            let mut over = vec![false; matched_cols.len()];
            let _ = sift_pg_card_op(
                1,
                index,
                p.part,
                p.dir.add(s.g as usize).cast(),
                s.g,
                matched_cols.as_mut_ptr().cast(),
                over.as_mut_ptr().cast(),
                matched_cols.len() as c_int,
                err,
            );
            if err_failed(err) {
                return;
            }
            let scale = (p.rows as f64) / ((*p.d).nrows.max(1) as f64);
            for ((&leaf, &nent), &ov) in matched_leaves
                .iter()
                .zip(matched_entries.iter())
                .zip(over.iter())
            {
                if ov {
                    unheld[leaf] += f64::from(nent) * scale;
                }
            }
        }
    }
}

#[inline]
const fn zone_has_int_range(z: &SiftZone) -> bool {
    (z.flags & (SIFT_ZONE_NONE | SIFT_ZONE_FLOAT)) == 0
}

#[inline]
const fn card_zone_of(z: &SiftZone) -> CSiftCardZone {
    let ints = zone_has_int_range(z);
    let mut flags = 0u32;
    if (z.flags & SIFT_ZONE_KEY_ALL_ABSENT) != 0 {
        flags |= SIFT_CZONE_KEY_NONE as u32;
    }
    if (z.flags & SIFT_ZONE_KEY_ALL_PRESENT) != 0 {
        flags |= SIFT_CZONE_KEY_ALL as u32;
    }
    CSiftCardZone {
        min: if ints { z.min_bits as i64 } else { i64::MIN },
        max: if ints { z.max_bits as i64 } else { i64::MAX },
        nnull: z.nnull,
        flags,
    }
}

#[derive(Default)]
struct ZoneFold {
    min: i64,
    max: i64,
    any: bool,
    rows: u64,
    null_rows: u64,
}

impl ZoneFold {
    fn add(&mut self, z: &CSiftCardZone, nrows: u32) {
        self.rows += u64::from(nrows);
        self.null_rows += u64::from(z.nnull.min(nrows));
        if z.nnull >= nrows {
            return;
        }
        self.min = if self.any { self.min.min(z.min) } else { z.min };
        self.max = if self.any { self.max.max(z.max) } else { z.max };
        self.any = true;
    }
}

fn zone_shape(z: &[CSiftCardZone], nrows: &[u32], gmin: i64, gmax: i64) -> (f64, f64) {
    let range = (gmax as f64) - (gmin as f64);
    let mut span = 0.0f64;
    let mut pairs = 0i64;
    let mut net = 0i64;
    let mut prev: Option<i64> = None;
    let mut used = 0u32;
    for (zi, &nr) in z.iter().zip(nrows.iter()) {
        if zi.nnull >= nr {
            continue;
        }
        span += if range > 0.0 {
            ((zi.max as f64) - (zi.min as f64)) / range
        } else {
            1.0
        };
        used += 1;
        if let Some(pmin) = prev {
            pairs += 1;
            net += match zi.min.cmp(&pmin) {
                core::cmp::Ordering::Greater => 1,
                core::cmp::Ordering::Less => -1,
                core::cmp::Ordering::Equal => 0,
            };
        }
        prev = Some(zi.min);
    }
    let overlap = if used > 0 {
        (span / f64::from(used)).min(1.0)
    } else {
        0.0
    };
    let mono = if pairs > 0 {
        (net as f64) / (pairs as f64)
    } else {
        0.0
    };
    (overlap, mono)
}

fn zone_hist(
    z: &[CSiftCardZone],
    nrows: &[u32],
    weights: &[f64],
    gmin: i64,
    gmax: i64,
    bounds: &mut [i64; SIFT_CARD_HIST_BUCKETS + 1],
) -> usize {
    let mut steps: Vec<(i64, f64)> = Vec::with_capacity(z.len() * 2);
    let mut total = 0.0f64;
    let mut zones = 0u32;
    for ((zi, &nr), &wt) in z.iter().zip(nrows.iter()).zip(weights.iter()) {
        if zi.nnull < nr {
            let w = f64::from(nr - zi.nnull) * wt;
            let d = w / ((zi.max as f64) - (zi.min as f64) + 1.0);
            steps.push((zi.min, d));
            steps.push((zi.max.saturating_add(1), -d));
            total += w;
            zones += 1;
        }
    }
    if zones < 2 {
        return 0;
    }
    steps.sort_by_key(|&(at, _)| at);
    bounds[0] = gmin;
    let mut acc = 0.0f64;
    let mut dens = 0.0f64;
    let mut j = 1usize;
    for e in 0..steps.len().saturating_sub(1) {
        if j >= SIFT_CARD_HIST_BUCKETS {
            break;
        }
        let width = (steps[e + 1].0 as f64) - (steps[e].0 as f64);
        dens += steps[e].1;
        while j < SIFT_CARD_HIST_BUCKETS
            && dens > 0.0
            && acc + dens * width >= total * (j as f64) / (SIFT_CARD_HIST_BUCKETS as f64)
        {
            let target = total * (j as f64) / (SIFT_CARD_HIST_BUCKETS as f64);
            let pos = steps[e].0.saturating_add(((target - acc) / dens) as i64);
            bounds[j] = pos.min(gmax).max(bounds[j - 1]);
            j += 1;
        }
        acc += dens * width;
    }
    while j < SIFT_CARD_HIST_BUCKETS {
        bounds[j] = gmax;
        j += 1;
    }
    bounds[SIFT_CARD_HIST_BUCKETS] = gmax;
    SIFT_CARD_HIST_BUCKETS
}

struct LeafFold {
    z: Vec<CSiftCardZone>,
    nrows: Vec<u32>,
    weights: Vec<f64>,
    ints: bool,
    zones: bool,
    rows: f64,
    null_rows: f64,
    key_rows: f64,
    key_known: bool,
}

impl LeafFold {
    fn empty() -> Self {
        Self {
            z: Vec::new(),
            nrows: Vec::new(),
            weights: Vec::new(),
            ints: true,
            zones: true,
            rows: 0.0,
            null_rows: 0.0,
            key_rows: 0.0,
            key_known: true,
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn fold_leaf(
    index: *mut c_void,
    locator: CRelFileLocator,
    parts: &[CF2CardPart],
    leaf: usize,
    max_granules: usize,
    lf: &mut LeafFold,
    zf: &mut ZoneFold,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `index` and `parts` are valid.
    unsafe {
        let zsz = size_of::<SiftZone>() as u64;
        for pk in parts {
            let part = card_open_part(index, locator, &pk.d, pk.part_id as u32, err);
            if err_failed(err) {
                return;
            }
            let col = if pk.phys.is_null() {
                leaf as c_int
            } else {
                c_int::from(*pk.phys.add(leaf))
            };
            let zs = sift_part_section(part, SEC_ZONES);
            let (ncols, _) = part_hdr_dims(part);
            if col < 0
                || zs.is_null()
                || sec_len(zs.cast()) != u64::from(ncols) * u64::from(pk.ng) * zsz
            {
                lf.zones = false;
                continue;
            }
            let mut zbuf = vec![
                SiftZone {
                    min_bits: 0,
                    max_bits: 0,
                    nnull: 0,
                    flags: 0,
                };
                pk.ng as usize
            ];
            let off = u64::from(col as u32) * u64::from(pk.ng) * zsz;
            if !sift_f2e_pg_part_read_sec(
                index,
                part,
                zs.cast(),
                off,
                u64::from(pk.ng) * zsz,
                zbuf.as_mut_ptr().cast(),
                err,
            ) || err_failed(err)
            {
                return;
            }
            let weight = (pk.rows as f64) / (pk.d.nrows.max(1) as f64);
            for (g, zg) in zbuf.iter().enumerate() {
                if lf.z.len() >= max_granules {
                    break;
                }
                let nr = *pk.gnrows.add(g);
                let cz = card_zone_of(zg);
                lf.z.push(cz);
                lf.weights.push(weight);
                lf.nrows.push(nr);
                lf.rows += f64::from(nr) * weight;
                lf.null_rows += f64::from(zg.nnull.min(nr)) * weight;
                lf.ints &= zone_has_int_range(zg) || zg.nnull >= nr;
                if zone_has_int_range(zg) {
                    zf.add(&cz, nr);
                }
                if (zg.flags & SIFT_ZONE_KEY_ALL_PRESENT) != 0 {
                    lf.key_rows += f64::from(nr) * weight;
                } else {
                    lf.key_known &= (zg.flags & SIFT_ZONE_KEY_ALL_ABSENT) != 0;
                }
            }
        }
    }
}

fn fill_leaf(
    cs: &mut CSiftColCardStats,
    lf: &LeafFold,
    zf: &ZoneFold,
    all_parts: bool,
    total_rows: u64,
) {
    cs.total_rows = total_rows;
    cs.flags |= SIFT_CSTAT_KEY_LEAF;
    if !all_parts || !lf.zones {
        cs.flags |= SIFT_CSTAT_SAMPLED;
    }
    if lf.zones {
        let (snull, skey) =
            scale_card_leaf_counts(all_parts, total_rows, lf.rows, lf.null_rows, lf.key_rows);
        cs.null_rows = snull;
        if lf.key_known {
            cs.flags |= SIFT_CSTAT_HAS_KEY_PRESENT;
            cs.key_present_rows = skey;
        }
    }
    if lf.zones && lf.ints && zf.any {
        cs.flags |= SIFT_CSTAT_HAS_RANGE;
        cs.min_i64 = zf.min;
        cs.max_i64 = zf.max;
        let (ov, mono) = zone_shape(&lf.z, &lf.nrows, zf.min, zf.max);
        cs.zone_overlap_ratio = ov;
        cs.zone_monotonicity = mono;
        if (cs.flags & SIFT_CSTAT_HAS_HIST) == 0
            && zone_hist(
                &lf.z,
                &lf.nrows,
                &lf.weights,
                zf.min,
                zf.max,
                &mut cs.hist_bounds,
            ) > 0
        {
            cs.flags |= SIFT_CSTAT_HAS_HIST;
            cs.n_hist = SIFT_CARD_HIST_BUCKETS as u8;
        }
    }
    cs.avg_dec_bytes_row = cs.avg_comp_bytes_row.max(8.0);
}

pub(super) unsafe fn copy_chosen_parts(
    fv: *mut CF2CardView,
    chosen: &[CardPart],
    ncols: usize,
) -> u64 {
    // SAFETY: `fv.chosen` holds `SIFT_AGG_CARD_PARTS` entries; allocates in `fv.cx`.
    unsafe {
        let cx = (*fv).cx.cast::<HostMemCtx>();
        let mut granules = 0u64;
        for (k, ch) in chosen.iter().enumerate() {
            let fp = &mut (*fv).chosen[k];
            fp.d = *ch.d;
            fp.part_id = ch.part_id;
            fp.rows = ch.rows;
            fp.ng = ch.ng;
            fp.gnrows = host_alloc_in(cx, (fp.ng.max(1) as usize) * size_of::<u32>(), 4, false)
                .cast::<u32>();
            for g in 0..(fp.ng as usize) {
                *fp.gnrows.add(g) = (*ch.dir.add(g)).nrows as u32;
            }
            if !ch.phys.is_null() {
                fp.phys =
                    host_alloc_in(cx, ncols.max(1) * size_of::<i16>(), 2, false).cast::<i16>();
                ptr::copy_nonoverlapping(ch.phys, fp.phys, ncols);
            }
            granules += u64::from(ch.ng);
        }
        granules
    }
}

pub(super) unsafe fn count_and_choose_parts(
    rel: *mut c_void,
    locator: CRelFileLocator,
    store: *const c_void,
    plan: &CSiftPlanSnapshot,
    chosen: &mut [CardPart; SIFT_AGG_CARD_PARTS],
    need_stats: bool,
    err: *mut SiftErrBuf,
) -> (u32, usize, u64) {
    // SAFETY: `plan` covers `npartitions`.
    unsafe {
        let mut total_parts = 0u32;
        for i in 0..(plan.npartitions.max(0) as usize) {
            total_parts += (*plan.partlists.add(i)).nparts as u32;
        }
        let mut read_rows = 0u64;
        let nchosen = choose_parts(
            rel,
            locator,
            store,
            plan,
            chosen,
            total_parts,
            &mut read_rows,
            need_stats,
            err,
        );
        (total_parts, nchosen, read_rows)
    }
}

unsafe fn hydrate_chosen(
    rel: *mut c_void,
    fv: *mut CF2CardView,
    work: *mut c_void,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `rel`, `fv`, `work` are valid.
    unsafe {
        let plan_p = sift_pg_card_op(
            2,
            rel,
            work,
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            err,
        )
        .cast::<CSiftPlanSnapshot>();
        if err_failed(err) || plan_p.is_null() {
            return;
        }
        let mut meta = CF2ScanRelMeta::default();
        if !sift_pg_scan_rel_meta(rel, (*fv).is_table, &mut meta, err) || err_failed(err) {
            return;
        }
        if (*fv).has_shm_key
            && (meta.schema_hash != (*fv).shm_key.schema_hash
                || meta.ncols as u32 != (*fv).view.ncols)
        {
            (*fv).nchosen = 0;
            (*fv).granules = 0;
            (*fv).needs_chosen = false;
            (*fv).has_shm_key = false;
            (*fv).sample_stale = true;
            return;
        }
        let plan = &*plan_p;
        let mut chosen = [CardPart::default(); SIFT_AGG_CARD_PARTS];
        let (total_parts, nchosen, _) =
            count_and_choose_parts(rel, meta.locator, meta.store, plan, &mut chosen, false, err);
        if err_failed(err) {
            return;
        }
        let granules = copy_chosen_parts(fv, &chosen[..nchosen], meta.ncols.max(0) as usize);
        if (*fv).has_shm_key
            && (plan.manifest_version != (*fv).shm_key.manifest_version
                || granules != u64::from((*fv).granules))
        {
            (*fv).has_shm_key = false;
            (*fv).sample_stale = true;
            (*fv).live = plan.total_rows.saturating_sub(plan.total_dead);
            (*fv).all_parts = (nchosen as u32) == total_parts && !(*fv).view.has_l0;
        }
        (*fv).nchosen = nchosen as u32;
        (*fv).granules = granules as u32;
        (*fv).needs_chosen = false;
    }
}

/// Direct C-ABI export of `sift_f2_card_ensure_col` (stored in `SiftCardStatsView.ensure_col`).
///
/// # Safety
/// `s` must be a valid `F2CardView` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_card_ensure_col(s: *const SiftCardStatsView, col: u32) {
    if s.is_null() {
        return;
    }
    // SAFETY: `F2CardView` has `SiftCardStatsView` at offset 0.
    unsafe {
        let fv = s.cast_mut().cast::<CF2CardView>();
        if col >= (*fv).view.ncols || *(*fv).col_loaded.add(col as usize) != 0 {
            return;
        }
        let cs = &mut *(*fv)
            .view
            .cols
            .cast_mut()
            .cast::<CSiftColCardStats>()
            .add(col as usize);
        if (*fv).nchosen == 0 && !(*fv).needs_chosen {
            let lf = LeafFold::empty();
            let zf = ZoneFold::default();
            fill_leaf(cs, &lf, &zf, (*fv).all_parts, (*fv).live);
            *(*fv).col_loaded.add(col as usize) = 1;
            return;
        }
        pg_rs_call(ptr::null_mut(), |eb| {
            let rel = pg_rel_open(6, (*fv).relid, eb);
            if err_failed(eb) {
                return err_status(eb);
            }
            let mut work = ptr::null_mut();
            let cur_cx = mcxt_cur(eb);
            let _ =
                sift_host_pg_mcxt_create_small(cur_cx, c"sift card leaf".as_ptr(), &mut work, eb);
            if err_failed(eb) {
                pg_rel_close(9, rel, eb);
                return err_status(eb);
            }
            let old = mcxt_switch(work, eb);
            if (*fv).needs_chosen {
                hydrate_chosen(rel, fv, work, eb);
            }
            if !err_failed(eb) {
                let mut lf = LeafFold::empty();
                let mut zf = ZoneFold::default();
                if (*fv).nchosen == 0 {
                    fill_leaf(cs, &lf, &zf, (*fv).all_parts, (*fv).live);
                } else {
                    let mut meta = CF2ScanRelMeta::default();
                    let _ = sift_pg_scan_rel_meta(rel, (*fv).is_table, &mut meta, eb);
                    if !err_failed(eb) {
                        let nch = (*fv).nchosen as usize;
                        fold_leaf(
                            rel,
                            meta.locator,
                            core::slice::from_raw_parts((*fv).chosen.as_ptr(), nch),
                            col as usize,
                            (*fv).granules as usize,
                            &mut lf,
                            &mut zf,
                            eb,
                        );
                    }
                    if !err_failed(eb) {
                        fill_leaf(cs, &lf, &zf, (*fv).all_parts, (*fv).live);
                        let n_samp = (*fv).view.n_sample;
                        let stride = (*fv).stride;
                        if !(*fv).sample_stale
                            && lf.zones
                            && lf.z.len() == (*fv).granules as usize
                            && n_samp > 0
                            && stride > 0
                            && u64::from(n_samp - 1) * u64::from(stride) < lf.z.len() as u64
                        {
                            let cz = host_alloc_in(
                                (*fv).cx.cast::<HostMemCtx>(),
                                (n_samp as usize) * size_of::<CSiftCardZone>(),
                                8,
                                false,
                            )
                            .cast::<CSiftCardZone>();
                            if !cz.is_null() {
                                for i in 0..(n_samp as usize) {
                                    *cz.add(i) = lf.z[i * (stride as usize)];
                                }
                                *(*fv).col_zones.add(col as usize) = cz;
                            }
                        }
                    }
                }
                if !err_failed(eb) {
                    *(*fv).col_loaded.add(col as usize) = 1;
                    if (*fv).has_shm_key && (*fv).nchosen > 0 {
                        card_shm_update_col_impl(rel, fv.cast(), col);
                    }
                }
            }
            let _ = mcxt_switch(old, eb);
            let _ = sift_host_pg_mcxt_delete(work, eb);
            pg_rel_close(9, rel, eb);
            err_status(eb)
        });
    }
}
