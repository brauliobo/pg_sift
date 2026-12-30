use super::F2ColCardStats;
use super::card::{
    CF2CardPart, CF2CardView, CSiftPlanSnapshot, CardPart, CardSample, SIFT_AGG_CARD_PARTS,
    card_open_part, choose_parts,
};
use crate::abi_readers::{part_hdr_dims, sec_len};
use crate::common::{call_eb, err_failed, err_status, host_alloc_in, result_to_status};
use crate::consts::CARD_HIST_BUCKETS;
use crate::scan::fill::pg_scan::{
    CF2ScanRelMeta, ScanRelation, mcxt_cur, sift_f2e_pg_part_read_sec,
    sift_host_pg_mcxt_create_small, sift_host_pg_mcxt_delete, sift_pg_scan_rel_meta,
};
use crate::stats::card_shm::card_shm_update_col_impl;
use crate::stats::colstat::CRelFileLocator;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftCardZone;
use sift_abi::format::{SIFT_ZONE_KEY_ALL_ABSENT, SIFT_ZONE_KEY_ALL_PRESENT};
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_agg::card_fold::scale_card_leaf_counts;
use sift_pg_agg_plan::plan::cost::model::SiftCardStatsView;
use sift_pg_base::abi::consts::SIFT_CSTAT_HAS_RANGE;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::part::base::read::sift_part_section;
const SIFT_CSTAT_HAS_KEY_PRESENT: u16 = 1 << 2;
use crate::consts::SIFT_CSTAT_HAS_HIST;
const SIFT_CSTAT_SAMPLED: u16 = 1 << 6;
const SIFT_CSTAT_KEY_LEAF: u16 = 1 << 8;
const SIFT_CZONE_KEY_NONE: u8 = 1;
const SIFT_CZONE_KEY_ALL: u8 = 2;
use sift_pg_f2_storage::consts::SEC_ZONES;
#[inline]
fn col_leaf(p: &CardPart, ncols: usize, col: u16) -> c_int {
    for leaf in 0..ncols {
        let pc = if p.phys.is_null() {
            leaf as i32
        } else {
            c_int::from(unsafe { *p.phys.add(leaf) })
        };
        if pc == c_int::from(col) {
            return leaf as i32;
        }
    }
    -1
}
pub(super) unsafe fn sample_unheld(
    index: *mut HostRel,
    parts: &[CardPart],
    at: &[CardSample],
    ncols: usize,
    unheld: &mut [f64],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for s in at {
            let p = &parts[s.part];
            let (mut matched_cols, mut matched_leaves) = (Vec::new(), Vec::new());
            let mut matched_entries = Vec::new();
            for e in sift_pg_base::guard::opt_slice(p.exc, p.nexc as usize) {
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
            let mut lg = leaf::preaggregate::LazyGranuleOpenDesc::new(
                s.g,
                index,
                p.part,
                p.dir.add(s.g as usize).cast(),
            );
            sift_pg_base::pg::error::pg_try(|eb| lg.call(eb))?;
            let hdr = lg.arg1;
            let scale = (p.rows as f64) / ((*p.d).nrows.max(1) as f64);
            for ((&col, &leaf), &nent) in matched_cols
                .iter()
                .zip(matched_leaves.iter())
                .zip(matched_entries.iter())
            {
                let mut ov = leaf::preaggregate::Chunks::new(i32::from(col), hdr.cast());
                let _ = sift_pg_base::pg::error::pg_try(|eb| ov.call(eb));
                if ov.flag0 {
                    unheld[leaf] += f64::from(nent) * scale;
                }
            }
        }
        Ok(())
    }
}
use crate::preagg::dist::zone_has_int_range;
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
    let (mut span, mut pairs, mut net) = (0.0f64, 0i64, 0i64);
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
    bounds: &mut [i64; CARD_HIST_BUCKETS + 1],
) -> usize {
    let mut steps: Vec<(i64, f64)> = Vec::with_capacity(z.len() * 2);
    let (mut total, mut zones) = (0.0f64, 0u32);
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
    sift_host::sort::sort_by_key(&mut steps[..], |&(at, _)| at);
    bounds[0] = gmin;
    let (mut acc, mut dens, mut j) = (0.0f64, 0.0f64, 1usize);
    for e in 0..steps.len().saturating_sub(1) {
        if j >= CARD_HIST_BUCKETS {
            break;
        }
        let width = (steps[e + 1].0 as f64) - (steps[e].0 as f64);
        dens += steps[e].1;
        while j < CARD_HIST_BUCKETS
            && dens > 0.0
            && acc + dens * width >= total * (j as f64) / (CARD_HIST_BUCKETS as f64)
        {
            let target = total * (j as f64) / (CARD_HIST_BUCKETS as f64);
            let pos = steps[e].0.saturating_add(((target - acc) / dens) as i64);
            bounds[j] = pos.min(gmax).max(bounds[j - 1]);
            j += 1;
        }
        acc += dens * width;
    }
    while j < CARD_HIST_BUCKETS {
        bounds[j] = gmax;
        j += 1;
    }
    bounds[CARD_HIST_BUCKETS] = gmax;
    CARD_HIST_BUCKETS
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
unsafe fn fold_leaf(
    index: *mut HostRel,
    locator: CRelFileLocator,
    parts: &[CF2CardPart],
    leaf: usize,
    max_granules: usize,
    lf: &mut LeafFold,
    zf: &mut ZoneFold,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let zsz = size_of::<SiftZone>() as u64;
        for pk in parts {
            let part = card_open_part(index, locator, &pk.d, pk.part_id as u32)?;
            let col = if pk.phys.is_null() {
                leaf as i32
            } else {
                c_int::from(*pk.phys.add(leaf))
            };
            let zs = sift_part_section(part.cast(), SEC_ZONES);
            let (ncols, _) = part_hdr_dims(part.cast());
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
            let ok = call_eb(|eb| {
                sift_f2e_pg_part_read_sec(
                    index,
                    part.cast(),
                    zs.cast(),
                    off,
                    u64::from(pk.ng) * zsz,
                    zbuf.as_mut_ptr().cast(),
                    eb,
                )
            })?;
            if !ok {
                return Ok(());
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
        Ok(())
    }
}
fn fill_leaf(
    cs: &mut F2ColCardStats,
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
            cs.n_hist = CARD_HIST_BUCKETS as u8;
        }
    }
    cs.avg_dec_bytes_row = cs.avg_comp_bytes_row.max(8.0);
}
pub(super) unsafe fn copy_chosen_parts(
    fv: *mut CF2CardView,
    chosen: &[CardPart],
    ncols: usize,
) -> u64 {
    unsafe {
        let (cx, mut granules) = ((*fv).cx, 0u64);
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
                sift_pg_base::guard::copy_opt(ch.phys, fp.phys, ncols);
            }
            granules += u64::from(ch.ng);
        }
        granules
    }
}
pub(super) unsafe fn count_and_choose_parts(
    rel: *mut HostRel,
    locator: CRelFileLocator,
    store: *const sift_pg_table::types::CSiftF2Store,
    plan: &crate::views::PlanView<'_>,
    chosen: &mut [CardPart; SIFT_AGG_CARD_PARTS],
    need_stats: bool,
) -> Result<(u32, usize, u64), sift_host::SiftError> {
    unsafe {
        let total_parts: u32 = plan
            .partlists()
            .iter()
            .map(|pl| pl.nparts.max(0) as u32)
            .sum();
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
        )?;
        Ok((total_parts, nchosen, read_rows))
    }
}
unsafe fn hydrate_chosen(
    rel: *mut HostRel,
    fv: *mut CF2CardView,
    work: *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut pc = leaf::preaggregate::PlanCacheGet {
            arg0: rel.cast(),
            arg1: work.cast(),
            ..Default::default()
        };
        sift_pg_base::pg::error::pg_try(|eb| pc.call(eb))?;
        let plan_p = pc.arg0.cast::<CSiftPlanSnapshot>();
        if plan_p.is_null() {
            return Ok(());
        }
        let mut meta = CF2ScanRelMeta::default();
        if !call_eb(|eb| sift_pg_scan_rel_meta(rel, (*fv).is_table, &mut meta, eb))? {
            return Ok(());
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
            return Ok(());
        }
        let plan = crate::views::PlanView::from_ref(&*plan_p);
        let mut chosen = [CardPart::default(); SIFT_AGG_CARD_PARTS];
        let (total_parts, nchosen, _) =
            count_and_choose_parts(rel, meta.locator, meta.store, &plan, &mut chosen, false)?;
        let granules = copy_chosen_parts(fv, &chosen[..nchosen], meta.ncols.max(0) as usize);
        if (*fv).has_shm_key
            && (plan.manifest_version() != (*fv).shm_key.manifest_version
                || granules != u64::from((*fv).granules))
        {
            (*fv).has_shm_key = false;
            (*fv).sample_stale = true;
            (*fv).live = plan.raw().total_rows.saturating_sub(plan.raw().total_dead);
            (*fv).all_parts = (nchosen as u32) == total_parts && !(*fv).view.has_l0;
        }
        (*fv).nchosen = nchosen as u32;
        (*fv).granules = granules as u32;
        (*fv).needs_chosen = false;
        Ok(())
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_card_ensure_col(s: *const SiftCardStatsView, col: u32) {
    if s.is_null() {
        return;
    }
    unsafe {
        let fv = s.cast_mut().cast::<CF2CardView>();
        if col >= (*fv).view.ncols || *(*fv).col_loaded.add(col as usize) != 0 {
            return;
        }
        let cs = &mut *(*fv)
            .view
            .cols
            .cast_mut()
            .cast::<F2ColCardStats>()
            .add(col as usize);
        if (*fv).nchosen == 0 && !(*fv).needs_chosen {
            let lf = LeafFold::empty();
            let zf = ZoneFold::default();
            fill_leaf(cs, &lf, &zf, (*fv).all_parts, (*fv).live);
            *(*fv).col_loaded.add(col as usize) = 1;
            return;
        }
        pg_global::call(|eb| {
            let rel = ScanRelation::Relation.open((*fv).relid, eb);
            sift_pg_base::try_status!(err_status(eb));
            let mut work = ptr::null_mut();
            let cur_cx = mcxt_cur();
            let _ =
                sift_host_pg_mcxt_create_small(cur_cx, c"sift card leaf".as_ptr(), &mut work, eb);
            if err_failed(eb) {
                ScanRelation::Relation.close(rel.cast(), true, eb);
                return err_status(eb);
            }
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(work);
            let mut step_res: Result<(), sift_host::SiftError> = Ok(());
            if (*fv).needs_chosen {
                step_res = hydrate_chosen(rel.cast(), fv, work);
            }
            if step_res.is_ok() {
                let mut lf = LeafFold::empty();
                let mut zf = ZoneFold::default();
                if (*fv).nchosen == 0 {
                    fill_leaf(cs, &lf, &zf, (*fv).all_parts, (*fv).live);
                } else {
                    let mut meta = CF2ScanRelMeta::default();
                    let _ = sift_pg_scan_rel_meta(rel.cast(), (*fv).is_table, &mut meta, eb);
                    if !err_failed(eb) {
                        let nch = (*fv).nchosen as usize;
                        step_res = fold_leaf(
                            rel.cast(),
                            meta.locator,
                            sift_pg_base::guard::opt_slice((*fv).chosen.as_ptr(), nch),
                            col as usize,
                            (*fv).granules as usize,
                            &mut lf,
                            &mut zf,
                        );
                    }
                    if step_res.is_ok() && !err_failed(eb) {
                        fill_leaf(cs, &lf, &zf, (*fv).all_parts, (*fv).live);
                        let (n_samp, stride) = ((*fv).view.n_sample, (*fv).stride);
                        if !(*fv).sample_stale
                            && lf.zones
                            && lf.z.len() == (*fv).granules as usize
                            && n_samp > 0
                            && stride > 0
                            && u64::from(n_samp - 1) * u64::from(stride) < lf.z.len() as u64
                        {
                            let cz = host_alloc_in(
                                (*fv).cx,
                                (n_samp as usize) * size_of::<CSiftCardZone>(),
                                8,
                                false,
                            )
                            .cast::<CSiftCardZone>();
                            if !cz.is_null() {
                                for (i, &z) in
                                    lf.z.iter()
                                        .step_by(stride as usize)
                                        .take(n_samp as usize)
                                        .enumerate()
                                {
                                    *cz.add(i) = z;
                                }
                                *(*fv).col_zones.add(col as usize) = cz;
                            }
                        }
                    }
                }
                if step_res.is_ok() && !err_failed(eb) {
                    *(*fv).col_loaded.add(col as usize) = 1;
                    if (*fv).has_shm_key && (*fv).nchosen > 0 {
                        card_shm_update_col_impl(rel.cast(), fv.cast(), col);
                    }
                }
            }
            if let Err(e) = step_res {
                let _ = result_to_status(eb, Err(e));
            }
            drop(_old_mcxt);
            let _ = sift_host_pg_mcxt_delete(work, eb);
            ScanRelation::Relation.close(rel.cast(), true, eb);
            err_status(eb)
        });
    }
}
