use crate::f2::storage::abi::base::{CGranuleDesc, CVariantExcSummary};
use crate::f2::storage::abi::structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftPart, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::op_dispatch::{
    scan_col_flags, scan_daymask_col, scan_dict_cache_info, scan_mask_empty, scan_needs_tix,
};
use crate::f2::storage::build::scan::sparse_gran::scan_run_granule_impl;
use crate::f2::storage::build::scan::types::{
    CGranuleWindow, COL_CMP_EQ, COL_CMP_KEY_EXISTS, COL_CMP_NOTNULL, CPartCx, CPartPreds, CScanPgInfo,
    CSiftLazyGranule, ExactCxGuard, FLG_AF_SEEN_ANY, FLG_HAS_PART_SINK, FLG_HAS_PINWIN, FLG_HAS_ROW_MASK, FLG_SURVEY,
    FLG_TIDS_UNNEEDED, GSTAT_BYTES_COMP, GSTAT_DIRTY, GSTAT_PRUNED_ROUTER, GSTAT_PRUNED_SKIP, GSTAT_PRUNED_TID,
    GSTAT_PRUNED_ZONE, GSTAT_SCANNED, GSTAT_SURVEY, SIFT_COLS_INT, SIFT_NULL_SPARSE_MAX_DIV, SIFT_PF_FIRST_GRANULES,
    SIFT_PF_WINDOW_GRANULES, SIFT_SKIP_ALL_MATCH, SIFT_SKIP_PRUNE, SIFT_STORE_PRUNE_SKIP, SIFT_STORE_PRUNE_ZONE,
    STAT_PART_PRUNED, STAT_READ, STAT_SKIP_PROBED, STAT_SPARSE, STAT_ZONE_SKIPPED, exc_blocks_pred_op,
    row_mask_for_granule, scan_pg_set, sift_scan_pg_gran_stat, sift_scan_pg_stat, skip_probe_one,
};
use crate::f2::storage::build::scan::{cur_mcxt, f2_bound_excludes, scan_part_preds_impl};
use crate::f2::storage::col_delta::srv_scan::{
    CSiftCdiMapSlot, sift_cdi_map_exceptions, sift_cdi_map_granule, sift_cdi_pin_exceptions,
};
use crate::f2::storage::col_delta::{check_interrupts, run_pg, run_pg_out};
use crate::f2::storage::cube::scope::sift_scope_router_wants;
use crate::f2::storage::l0::delvec::CDvGran;
use crate::f2::storage::l0::zone_verdict::{SiftZone, ZoneVerdict, sift_f2_zone_verdict};
use crate::f2::storage::meta::daymask::sift_daymask_overlaps;
use crate::f2::storage::part::pin_scan::sift_f2_exc_has;
use crate::f2::storage::part::point_dir::candidates::{sift_point_cands_next, sift_point_cands_rows};
use crate::f2::storage::part::skip_probe::{CSkipQuery, CSkipReader};
use crate::f2::storage::store::types_scan::CSiftDictPredCache;
use crate::host::SiftConjunctInit;
use core::ffi::c_int;
use core::ptr::{self, from_ref};
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::{HostF2Scan, HostPendingIndex, HostRel, HostSnap};
use sift_f2_l0::scan_algo::{eq_pass_selectivity, expand_point_cand_spans, price_filter_prior};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::CTidIndexEntry;

#[derive(Debug)]
pub struct PrefetchWindow<'a> {
    pub rel: &'a HostRel,
    pub scan: &'a HostF2Scan,
    pub pin: &'a mut CSiftF2PartPin,
    pub pp: &'a CPartPreds,
    pub schema: &'a CSiftColSchema,
    pub g0: u32,
    pub snap: Option<&'a HostSnap>,
    pub px: Option<&'a HostPendingIndex>,
    pub zones: &'a [*const SiftZone],
    pub bound_zones: Option<&'a [SiftZone]>,
    pub window: &'a mut CGranuleWindow,
    pub tix: Option<&'a [CTidIndexEntry]>,
    pub offer_zones: &'a mut [*const SiftZone],
    pub offer_exc: &'a mut [bool],
}

impl CPartPreds {
    pub fn remaps(&self, g: u32) -> bool {
        unsafe {
            crate::storage::col_delta::srv_scan::sift_cdi_map_remaps(
                self.cd_map.cast::<crate::manifest::col_delta_overlay::CSiftColDeltaPartMap>().as_ref(),
                g,
            )
        }
    }

    pub fn pending_granule(&self, g: u32, px: Option<&HostPendingIndex>, tix: Option<&CTidIndexEntry>) -> bool {
        let Some(px) = px else { return false };
        let Some(entry) = tix else { return true };
        unsafe {
            let pending = &*px.as_ptr().cast::<sift_pg_table::types::CSiftPendDelIndex>();
            self.remaps(g)
                || crate::storage::store::op_dispatch::pdel_may_hit(
                    pending,
                    &sift_abi::ffi::CSiftTidIndexEntry {
                        tid_min: entry.tid_min,
                        tid_max: entry.tid_max,
                        blk_bloom: entry.blk_bloom,
                    },
                )
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_sparse_rows_impl(
    rel: &HostRel,
    s: &HostF2Scan,
    schema: &CSiftColSchema,
    part: &CSiftPart,
    gd: Option<&CGranuleDesc>,
    exceptions: &[bool],
    decided: &mut [bool],
    rows: &mut [u16],
) -> Result<c_int, SiftError> {
    let Some(gd) = gd else {
        return Ok(-1);
    };
    let info = CScanPgInfo::load(s);
    let cap = gd.nrows / SIFT_NULL_SPARSE_MAX_DIV as u16;
    let out_len = usize::from(cap).min(rows.len());
    let out_sl = &mut rows[..out_len];
    let sv = crate::f2::storage::abi::ColSchemaRef::from_ref(schema);
    let preds = { info.predicates() };
    for (k, p) in preds.iter().enumerate() {
        let Some(d) = sv.col(p.col as usize) else {
            continue;
        };
        let (_, multi_lane, _) = scan_col_flags(schema, p.col, None);
        if decided[k] || p.op != COL_CMP_NOTNULL || d.parent >= 0 || d.lane > 0 || multi_lane || exceptions[k] {
            continue;
        }
        let n = super::op_dispatch_ops::scan_read_nonnull_rows(rel, part, gd, p.col, out_sl)?;
        if n <= c_int::from(cap) {
            decided[k] = true;
            return Ok(n);
        }
    }
    Ok(-1)
}

#[allow(clippy::too_many_arguments)]
fn probe_skips(
    rel: &HostRel,
    s: &HostF2Scan,
    part: &CSiftPart,
    pp: &CPartPreds,
    zones: &[*const SiftZone],
    g0: u32,
    g: u32,
    exceptions: &[bool],
    decided: &mut [bool],
) -> Result<bool, SiftError> {
    unsafe {
        let Some(skip_ref) = pp.skip.cast::<CSkipReader>().as_mut() else {
            return Ok(true);
        };
        if pp.sq.is_null() {
            return Ok(true);
        }
        let np = CScanPgInfo::load(s).npreds.max(0) as usize;
        for (k, &sqk) in (opt_slice(pp.sq, np)).iter().enumerate() {
            let Some(sq_ref) = sqk.cast::<CSkipQuery>().as_mut() else {
                continue;
            };
            if decided[k] || exceptions[k] {
                continue;
            }
            sift_scan_pg_stat(STAT_SKIP_PROBED, 1);
            let gi = (g - g0) as usize;
            let no_nulls = !zones[k].is_null() && opt_slice(zones[k], gi + 1)[gi].nnull == 0;
            let sv = skip_probe_one(rel, s, part, skip_ref, sq_ref, g, no_nulls)?;
            if sv == SIFT_SKIP_PRUNE {
                return Ok(false);
            }
            if sv == SIFT_SKIP_ALL_MATCH {
                decided[k] = true;
            }
        }
        Ok(true)
    }
}

#[allow(clippy::too_many_arguments)]
fn granule_ruled_out(
    rel: &HostRel,
    s: &HostF2Scan,
    schema: &CSiftColSchema,
    pin: &mut CSiftF2PartPin,
    pp: &CPartPreds,
    zones: &[*const SiftZone],
    g0: u32,
    g: u32,
    exc: &[CVariantExcSummary],
    tix: Option<&[CTidIndexEntry]>,
    decided: &mut [bool],
    exceptions: &mut [bool],
) -> Result<bool, SiftError> {
    unsafe {
        let info = CScanPgInfo::load(s);
        let part = &*pin.part_ptr();
        let entry = tix.map(|entries| &entries[g as usize]);
        let remapped = entry.is_some() && pp.remaps(g);
        let bridge_miss =
            entry.is_some_and(|te| (crate::host::bindings().agg.sift_f2_scan_bridge_granule_miss)(s, remapped, te));
        let router_miss = !bridge_miss
            && !info.router.is_null()
            && !sift_scope_router_wants(
                info.router.cast::<crate::storage::cube::scope::SiftScopeRouter>().as_ref(),
                part.hdr().part_gen,
                g,
            );
        if bridge_miss || router_miss {
            if router_miss {
                sift_scan_pg_gran_stat(s, GSTAT_PRUNED_ROUTER, 1);
            }
            if !info.bridge_seen.is_null() {
                *info.bridge_seen += 1;
            }
            return Ok(true);
        }
        let pp_exc = opt_slice(pp.exc, pp.nexc.max(0) as usize);
        let np = info.npreds.max(0) as usize;
        if pp.npatch > 0 || pp.nexc > 0 {
            for (k, p) in info.predicates().iter().enumerate() {
                let mut has_exc = pp.npatch > 0 && sift_f2_exc_has(pp.patch, pp.npatch, g, p.col);
                if !has_exc && pp.nexc > 0 && p.op != COL_CMP_KEY_EXISTS {
                    has_exc = exc_blocks_pred_op(rel, Some(pin), part, schema, p, pp_exc, g)?;
                }
                exceptions[k] = has_exc;
            }
        }
        let nrows = pin.granules().get(g as usize).map_or(0, |gd| u32::from(gd.nrows));
        let preds = info.predicates();
        let psets = opt_slice_mut(info.psets.cast::<crate::host::CSiftPredSet>(), np);
        let gi = (g - g0) as usize;
        let mut zone_skip = false;
        for k in 0..np {
            if zone_skip || zones[k].is_null() {
                continue;
            }
            let (p, z) = (&preds[k], &opt_slice(zones[k], gi + 1)[gi]);
            let col_def = &schema.cols()[p.col as usize];
            let zv = sift_f2_zone_verdict(
                from_ref(col_def).cast(),
                from_ref(p).cast(),
                z,
                nrows,
                exceptions[k],
                ptr::from_mut(&mut psets[k]).cast(),
            );
            zone_skip = zv == ZoneVerdict::ZNone;
            decided[k] = zv == ZoneVerdict::ZAll;
        }
        if !zone_skip && info.nzones > 0 {
            zone_skip = super::op_dispatch_ops::scan_zones_exclude(rel, s, schema, pin, g, nrows, exc)?;
        }
        if !zone_skip && pp.dm_use && !pp.daymask.is_null() {
            let dm_col = scan_daymask_col(pp);
            if !sift_f2_exc_has(pp.patch, pp.npatch, g, dm_col)
                && !sift_f2_exc_has(pp.exc, pp.nexc, g, dm_col)
                && !sift_daymask_overlaps(
                    pp.daymask.cast::<crate::storage::meta::daymask::SiftDaymaskC>().as_ref(),
                    g,
                    pp.dm_lo,
                    pp.dm_hi,
                )
            {
                zone_skip = true;
            }
        }
        if !info.bridge_seen.is_null() {
            *info.bridge_seen += 1;
        }
        if zone_skip {
            sift_scan_pg_stat(STAT_ZONE_SKIPPED, 1);
            sift_scan_pg_gran_stat(s, GSTAT_PRUNED_ZONE, 1);
            return Ok(true);
        }
        if entry.is_some_and(|te| (crate::host::bindings().agg.sift_f2_scan_tid_granule_miss)(s, remapped, te)) {
            sift_scan_pg_gran_stat(s, GSTAT_PRUNED_TID, 1);
            return Ok(true);
        }
        if !probe_skips(rel, s, part, pp, zones, g0, g, exceptions, decided)? {
            return Ok(true);
        }
        if info.ndyn_preds > 0 {
            let gm = sift_cdi_map_granule(pp.cd_map.cast(), g);
            let verdict = super::op_dispatch_ops::scan_dyn_prune_granule(
                rel,
                s,
                schema,
                pin,
                g,
                gm.cast::<crate::manifest::col_delta_overlay::CSiftColDeltaGranMap>().as_ref(),
            )?;
            if verdict == SIFT_STORE_PRUNE_ZONE {
                sift_scan_pg_stat(STAT_ZONE_SKIPPED, 1);
                sift_scan_pg_gran_stat(s, GSTAT_PRUNED_ZONE, 1);
                return Ok(true);
            }
            if verdict == SIFT_STORE_PRUNE_SKIP {
                sift_scan_pg_gran_stat(s, GSTAT_PRUNED_SKIP, 1);
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_granules(
    rel: &HostRel,
    s: &HostF2Scan,
    schema: &CSiftColSchema,
    pin: &mut CSiftF2PartPin,
    pp: &CPartPreds,
    g0: u32,
    g1: u32,
    px: Option<&HostPendingIndex>,
    snap: Option<&HostSnap>,
) -> Result<(), SiftError> {
    unsafe {
        let part = &*pin.part_ptr();
        let ng = part.hdr().ngranules as usize;
        let info = CScanPgInfo::load(s);
        let tix_ptr =
            if scan_needs_tix(s, px) { super::op_dispatch_ops::scan_pin_tidx(rel, pin)? } else { ptr::null() };
        let tix = (!tix_ptr.is_null()).then(|| opt_slice(tix_ptr, ng));
        let np = info.npreds.max(1) as usize;
        let preds = info.predicates();
        let mut zbuf = vec![ptr::null::<SiftZone>(); 2 * np];
        let (zones, offer_zones) = zbuf.split_at_mut(np);
        for (k, p) in preds.iter().enumerate() {
            let zp = super::op_dispatch_ops::scan_pin_zones(rel, pin, p.col)?;
            zones[k] = if zp.is_null() { ptr::null() } else { &opt_slice(zp, ng)[g0 as usize] };
        }
        let sink_leaves = opt_slice(info.sink_leaves, info.nsink_leaves.max(0) as usize);
        let bound_zones_ptr = if !info.bound.is_null() {
            let bcol = sink_leaves[info.bound_sink_leaf as usize];
            super::op_dispatch_ops::scan_pin_zones(rel, pin, bcol)?
        } else {
            ptr::null()
        };
        let bound_zones = (!bound_zones_ptr.is_null()).then(|| opt_slice(bound_zones_ptr, ng));
        let gcx = ExactCxGuard::new(McxtRef::from_raw(info.cx), c"sift f2 granule")?;
        let wstride = SIFT_PF_WINDOW_GRANULES * np;
        let mut bbuf = vec![false; 2 * wstride + 3 * np];
        let (win_dec, rest) = bbuf.split_at_mut(wstride);
        let (win_exc, rest) = rest.split_at_mut(wstride);
        let (offer_exc, rest) = rest.split_at_mut(np);
        let (dec_buf, exc_buf) = rest.split_at_mut(np);
        let mut win = CGranuleWindow {
            skipped: [false; SIFT_PF_WINDOW_GRANULES],
            decided: win_dec.as_mut_ptr(),
            exceptions: win_exc.as_mut_ptr(),
            base: g0,
            end: g0,
        };
        let mut cand = [0u16; SIFT_GRANULE_ROWS / (SIFT_NULL_SPARSE_MAX_DIV as usize) + 1];
        let pp_exc = opt_slice(pp.exc, pp.nexc.max(0) as usize);
        let has_rm = info.flag(FLG_HAS_ROW_MASK);
        for g in g0..g1 {
            check_interrupts()?;
            let pend_hit = pp.pending_granule(g, px, tix.and_then(|t| t.get(g as usize)));
            let nr = pin.granules().get(g as usize).map_or(0, |gd| usize::from(gd.nrows));
            let mask = row_mask_for_granule(s, has_rm, g, nr);
            if g == win.end && info.preloaded.is_null() {
                {
                    let _mg = sift_pg_base::pg::PgMcxtGuard::switch_to(gcx.as_mcxt());
                    let wn =
                        (if g == g0 { SIFT_PF_FIRST_GRANULES } else { SIFT_PF_WINDOW_GRANULES as u32 }).min(g1 - g);
                    win.base = g;
                    win.end = g + wn;
                    win_dec.fill(false);
                    win_exc.fill(false);
                    for i in 0..wn as usize {
                        win.skipped[i] = granule_ruled_out(
                            rel,
                            s,
                            schema,
                            pin,
                            pp,
                            &zones,
                            g0,
                            g + i as u32,
                            pp_exc,
                            tix,
                            &mut win_dec[i * np..(i + 1) * np],
                            &mut win_exc[i * np..(i + 1) * np],
                        )?;
                    }
                }
                gcx.reset();
                (crate::host::bindings().agg.sift_f2_prefetch_window)(PrefetchWindow {
                    rel,
                    scan: s,
                    pin,
                    pp,
                    schema,
                    g0,
                    snap,
                    px,
                    zones: &zones,
                    bound_zones,
                    window: &mut win,
                    tix,
                    offer_zones,
                    offer_exc,
                })?;
            }
            let wi = if info.preloaded.is_null() { (g - win.base) as usize } else { 0 };
            if win.skipped[wi] {
                continue;
            }
            if !info.preloaded.is_null()
                && let Some(bz) = bound_zones
            {
                let bcol = sink_leaves[info.bound_sink_leaf as usize];
                let bexc = sift_f2_exc_has(pp.exc, pp.nexc, g, bcol);
                if f2_bound_excludes(info.bound.as_ref(), bz.get(g as usize), bexc) {
                    sift_scan_pg_gran_stat(s, GSTAT_PRUNED_ZONE, 1);
                    continue;
                }
            }
            if info.flag(FLG_SURVEY) {
                sift_scan_pg_gran_stat(s, GSTAT_SURVEY, 1);
                continue;
            }
            if let Some(m) = mask
                && scan_mask_empty(m, nr)
            {
                sift_scan_pg_gran_stat(s, GSTAT_PRUNED_TID, 1);
                continue;
            }
            let dg = super::op_dispatch_ops::scan_pin_dv_granule(rel, pin, g)?.cast::<CDvGran>().as_ref();
            if mask.is_none() && info.flag(FLG_HAS_PINWIN) {
                if super::filters::take(s, rel, schema, pin, pp, g, &win_dec[wi * np..], px, snap)? {
                    if let Some(dg_ref) = dg
                        && from_ref(dg_ref).cast::<u16>().read_unaligned() > 0
                    {
                        sift_scan_pg_gran_stat(s, GSTAT_DIRTY, nr as u64);
                    }
                    sift_scan_pg_gran_stat(s, GSTAT_SCANNED, 1);
                    continue;
                }
            }
            let outer_cx = McxtRef::from_raw(cur_mcxt());
            {
                let _mg = sift_pg_base::pg::PgMcxtGuard::switch_to(gcx.as_mcxt());
                super::op_dispatch_ops::scan_cfstr_memo_open(gcx.as_mcxt())?;
                if !info.preloaded.is_null() && !(*info.preloaded).decided.is_null() {
                    dec_buf.copy_from_slice(opt_slice((*info.preloaded).decided, np));
                } else {
                    dec_buf.copy_from_slice(&win_dec[wi * np..(wi + 1) * np]);
                }
                let exc_sl: &[bool] = if info.preloaded.is_null() {
                    &win_exc[wi * np..(wi + 1) * np]
                } else {
                    exc_buf.fill(false);
                    if pp.npatch > 0 || pp.nexc > 0 {
                        for (k, p) in info.predicates().iter().enumerate() {
                            let mut he = pp.npatch > 0 && sift_f2_exc_has(pp.patch, pp.npatch, g, p.col);
                            if !he && pp.nexc > 0 && p.op != COL_CMP_KEY_EXISTS {
                                he = exc_blocks_pred_op(rel, Some(pin), part, schema, p, pp_exc, g)?;
                            }
                            exc_buf[k] = he;
                        }
                    }
                    &exc_buf
                };
                sift_scan_pg_stat(STAT_READ, 1);
                let gd_opt = pin.granules().get(g as usize);
                let ncand = if !info.preloaded.is_null() {
                    -1
                } else if !info.cands.is_null() {
                    sift_point_cands_rows(&*info.cands.cast(), g, &mut cand)
                } else {
                    scan_sparse_rows_impl(rel, s, schema, part, gd_opt, exc_sl, dec_buf, &mut cand)?
                };
                if ncand >= 0 {
                    sift_scan_pg_stat(STAT_SPARSE, 1);
                }
                let mut lg: CSiftLazyGranule = FromZeros::new_zeroed();
                if !info.preloaded.is_null() {
                    lg = *(*info.preloaded).granule;
                } else {
                    super::op_dispatch_ops::scan_lazy_granule_open_desc(
                        rel,
                        part,
                        g,
                        &pin.granules()[g as usize],
                        &mut lg,
                    )?;
                    sift_scan_pg_gran_stat(s, GSTAT_BYTES_COMP, u64::from(lg.prefix_len));
                }
                scan_run_granule_impl(
                    rel,
                    s,
                    schema,
                    part,
                    pp,
                    dg,
                    px,
                    snap,
                    gcx.as_mcxt(),
                    g,
                    &mut lg,
                    dec_buf,
                    exc_sl,
                    mask,
                    ncand,
                    &mut cand,
                    pend_hit,
                    None,
                    outer_cx,
                )?;
            }
            gcx.reset();
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_span_impl(
    rel: &HostRel,
    s: &HostF2Scan,
    schema: &CSiftColSchema,
    pin: &mut CSiftF2PartPin,
    pp: &CPartPreds,
    lo: u32,
    hi: u32,
    px: Option<&HostPendingIndex>,
    snap: Option<&HostSnap>,
) -> Result<(), SiftError> {
    unsafe {
        let info = CScanPgInfo::load(s);
        if info.cands.is_null() {
            return scan_granules(rel, s, schema, pin, pp, lo, hi, px, snap);
        }
        let spans = expand_point_cand_spans(lo, hi, |at| sift_point_cands_next(&*info.cands.cast(), at));
        for (a, b) in spans {
            scan_granules(rel, s, schema, pin, pp, a, b, px, snap)?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn scan_span(
    rel: *mut HostRel,
    s: *mut HostF2Scan,
    schema: *const CSiftColSchema,
    pin: *mut CSiftF2PartPin,
    pp: *const CPartPreds,
    lo: u32,
    hi: u32,
    px: *const HostPendingIndex,
    snap: *mut HostSnap,
) {
    unsafe {
        let open = sift_pg_base::pg::held(rel);

        run_pg(Some(open), || {
            use sift_pg_base::view::{require_mut, require_ref};
            scan_span_impl(
                open,
                require_ref(s, "scan")?,
                require_ref(schema, "schema")?,
                require_mut(pin, "part pin")?,
                require_ref(pp, "part predicates")?,
                lo,
                hi,
                px.as_ref(),
                snap.as_ref(),
            )
        });
    }
}
fn price_filter(
    rel: &HostRel,
    s: &HostF2Scan,
    pin: &mut CSiftF2PartPin,
    pp: &CPartPreds,
    schema: &CSiftColSchema,
) -> Result<(), SiftError> {
    unsafe {
        let info = CScanPgInfo::load(s);
        if info.flag(FLG_AF_SEEN_ANY) || info.npreds <= 0 {
            return Ok(());
        }
        let np = info.npreds as usize;
        let order = &mut *info.order;
        let mut init: Vec<SiftConjunctInit> = order.states().iter().map(SiftConjunctInit::from).collect();
        let sv = crate::f2::storage::abi::ColSchemaRef::from_ref(schema);
        let ng = pin.granules().len();
        let preds = info.predicates();
        let cfs = opt_slice(pp.cf, np);
        for (k, slot) in init.iter_mut().enumerate().take(np) {
            let p = &preds[k];
            let dc = cfs[k].part.cast::<CSiftDictPredCache>().as_ref();
            let (has_dict, n_matches, n_maybe, total_dict) = scan_dict_cache_info(dc);
            let is_int_eq =
                !has_dict && p.op == COL_CMP_EQ && sv.col(p.col as usize).is_some_and(|c| c.store == SIFT_COLS_INT);
            let esel = if is_int_eq {
                let zp = super::op_dispatch_ops::scan_pin_zones(rel, pin, p.col)?;
                if zp.is_null() {
                    1.0
                } else {
                    let zs = crate::guard::opt_slice(zp, ng);
                    let pairs: Vec<(i64, i64, u32)> =
                        zs.iter().map(|z| (z.min_bits as i64, z.max_bits as i64, z.flags)).collect();
                    eq_pass_selectivity(&pairs)
                }
            } else {
                1.0
            };
            let (pass, cpu) = price_filter_prior(
                has_dict,
                n_matches,
                n_maybe,
                total_dict,
                is_int_eq,
                slot.pass_prior,
                slot.cpu_ns_row,
                esel,
            );
            slot.pass_prior = pass;
            slot.cpu_ns_row = cpu;
        }
        order.reset(&init, order.io_cold());
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn part_open_slot_impl(
    rel: &HostRel,
    s: &HostF2Scan,
    slot: Option<&mut CSiftCdiMapSlot>,
    schema: &CSiftColSchema,
    e: &CSiftPartitionEntry,
    tv: Option<&CSiftPartTailView>,
    ver: u64,
    pin: &mut CSiftF2PartPin,
    snap: Option<&HostSnap>,
    only_g: u32,
    cx: &mut CPartCx,
) -> Result<bool, SiftError> {
    unsafe {
        let patched = tv.is_some_and(|t| t.has_col_delta);
        cx.pin = pin;
        {
            let (exc, cd_map) = sift_cdi_pin_exceptions(s, slot, rel, schema, e, tv, ver, pin, snap, only_g)?;
            let patch = sift_cdi_map_exceptions(s, cd_map, schema, &[])?;
            cx.pp.exc = if exc.is_empty() { ptr::null() } else { exc.as_ptr() };
            cx.pp.nexc = exc.len() as i32;
            cx.pp.cd_map = cd_map.map_or(ptr::null(), |m| core::ptr::from_ref(m).cast());
            cx.pp.patch = if patch.is_empty() { ptr::null() } else { patch.as_ptr() };
            cx.pp.npatch = patch.len() as i32;
        }
        let exc_sl = opt_slice(cx.pp.exc, cx.pp.nexc.max(0) as usize);
        let part_ref = &*pin.part_ptr();
        if !(scan_part_preds_impl(rel, s, schema, part_ref, exc_sl, &mut cx.pp)?) {
            sift_scan_pg_stat(STAT_PART_PRUNED, 1);
            return Ok(false);
        }
        let desc = pin.desc.get();
        super::op_dispatch_ops::scan_stride_begin_and_seed(rel, s, pin, part_ref, &desc, &mut cx.pp)?;
        let info = CScanPgInfo::load(s);
        price_filter(rel, s, pin, &cx.pp, schema)?;
        if info.npreds > 0 && info.flag(FLG_HAS_PART_SINK) {
            let _ = super::op_dispatch_ops::scan_call_part_sink(s, info.part.as_ref(), false)?;
        }
        let info2 = CScanPgInfo::load(s);
        scan_pg_set(s, 1, usize::from(info2.flag(FLG_TIDS_UNNEEDED)));
        let found = (crate::host::bindings().agg.sift_f2_scan_point)(rel, s, schema, pin, patched, &mut cx.pc)?;
        scan_pg_set(s, 3, if found { core::ptr::from_mut(&mut cx.pc) as usize } else { 0 });
        Ok(true)
    }
}
pub unsafe extern "C" fn part_open_slot(
    rel: *mut HostRel,
    s: *mut HostF2Scan,
    slot: *mut CSiftCdiMapSlot,
    schema: *const CSiftColSchema,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    pin: *mut CSiftF2PartPin,
    snap: *mut HostSnap,
    only_g: u32,
    cx: *mut CPartCx,
) -> bool {
    unsafe {
        let open = sift_pg_base::pg::held(rel);

        run_pg_out(Some(open), false, || {
            part_open_slot_impl(
                open,
                &*s,
                slot.as_mut(),
                &*schema,
                &*e,
                tv.as_ref(),
                ver,
                &mut *pin,
                snap.as_ref(),
                only_g,
                &mut *cx,
            )
        })
    }
}
pub unsafe extern "C" fn part_open(
    rel: *mut HostRel,
    s: *mut HostF2Scan,
    schema: *const CSiftColSchema,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    pin: *mut CSiftF2PartPin,
    snap: *mut HostSnap,
    only_g: u32,
    cx: *mut CPartCx,
) -> bool {
    unsafe { part_open_slot(rel, s, ptr::null_mut(), schema, e, tv, ver, pin, snap, only_g, cx) }
}
