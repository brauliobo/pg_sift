use crate::f2::storage::abi::base::{CGranuleDesc, CVariantExcSummary};
use crate::f2::storage::abi::structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftPart, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::sparse_gran::{ScanRunGranuleImplArgs, scan_run_granule_impl};
use crate::f2::storage::build::scan::types::{
    CConjunctInit, CGranuleWindow, COL_CMP_EQ, COL_CMP_KEY_EXISTS, COL_CMP_NOTNULL, CPartCx,
    CPartPreds, CScanOp, CScanPgInfo, CSiftLazyGranule, ExactCxGuard, ExcBlocksPredOpArgs,
    FLG_AF_SEEN_ANY, FLG_HAS_PART_SINK, FLG_HAS_PINWIN, FLG_HAS_ROW_MASK, FLG_SURVEY,
    FLG_TIDS_UNNEEDED, GSTAT_BYTES_COMP, GSTAT_DIRTY, GSTAT_PRUNED_ROUTER, GSTAT_PRUNED_SKIP,
    GSTAT_PRUNED_TID, GSTAT_PRUNED_ZONE, GSTAT_SCANNED, GSTAT_SURVEY, SIFT_COLS_INT,
    SIFT_NULL_SPARSE_MAX_DIV, SIFT_PF_FIRST_GRANULES, SIFT_PF_WINDOW_GRANULES, SIFT_SKIP_ALL_MATCH,
    SIFT_SKIP_PRUNE, SIFT_STORE_PRUNE_SKIP, SIFT_STORE_PRUNE_ZONE, STAT_PART_PRUNED, STAT_READ,
    STAT_SKIP_PROBED, STAT_SPARSE, STAT_ZONE_SKIPPED, exc_blocks_pred_op, pg_op,
    sift_scan_pg_gran_stat, sift_scan_pg_misc_cb, sift_scan_pg_set, sift_scan_pg_stat,
    skip_probe_one,
};
use crate::f2::storage::build::scan::{cur_mcxt, scan_part_preds_impl, sift_f2_bound_excludes};
use crate::f2::storage::col_delta::srv_scan::{
    CSiftCdiMapSlot, SiftCdiPinExceptionsArgs, sift_cdi_map_granule, sift_cdi_part_patches,
    sift_cdi_pin_exceptions,
};
use crate::f2::storage::col_delta::{McxtRestoreGuard, check_interrupts, run_pg, run_pg_out};
use crate::f2::storage::common::{pg_alloc_in, pg_mcxt_reset};
use crate::f2::storage::cube::scope::sift_scope_router_wants;
use crate::f2::storage::l0::zone_verdict::{SiftZone, ZoneVerdict, sift_f2_zone_verdict};
use crate::f2::storage::meta::daymask::sift_daymask_overlaps;
use crate::f2::storage::part::pin_scan::sift_f2_exc_has;
use crate::f2::storage::part::point_dir::candidates::{
    sift_point_cands_next, sift_point_cands_rows,
};
use crate::host::sift_f2_pending_granule;
use crate::host::{sift_f2_scan_bridge_granule_miss, sift_f2_scan_tid_granule_miss};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_f2_l0::scan_algo::{
    PriceFilterPriorArgs, eq_pass_selectivity, expand_point_cand_spans, price_filter_prior,
};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
pub(crate) struct ScanSparseRowsImplArgs {
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) s: *const sift_abi::HostF2Scan,
    pub(crate) schema: *const CSiftColSchema,
    pub(crate) part: *const CSiftPart,
    pub(crate) gd: *const CGranuleDesc,
    pub(crate) exceptions: *const bool,
    pub(crate) decided: *mut bool,
    pub(crate) rows: *mut u16,
}
pub(crate) unsafe fn scan_sparse_rows_impl(
    ScanSparseRowsImplArgs {
        rel,
        s,
        schema,
        part,
        gd,
        exceptions,
        decided,
        rows,
    }: ScanSparseRowsImplArgs,
) -> Result<c_int, SiftError> {
    if gd.is_null() {
        return Ok(-1);
    }
    let info = unsafe { CScanPgInfo::load(s) };
    let cap = unsafe { (*gd).nrows } / SIFT_NULL_SPARSE_MAX_DIV as u16;
    for k in 0..info.npreds.max(0) as usize {
        let (dec_k, exc_k, p) =
            unsafe { (*decided.add(k), *exceptions.add(k), &*info.preds.add(k)) };
        let d = unsafe { &*(*schema).cols.add(p.col as usize) };
        let mut mop = CScanOp {
            schema,
            k: p.col,
            ..Default::default()
        };
        unsafe { sift_scan_pg_misc_cb(5, &mut mop) };
        if dec_k || p.op != COL_CMP_NOTNULL || d.parent >= 0 || d.lane > 0 || mop.b0 || exc_k {
            continue;
        }
        let mut op = CScanOp {
            rel,
            part,
            p0: gd.cast_mut().cast(),
            k: p.col,
            p1: rows.cast(),
            g: u32::from(cap),
            ..Default::default()
        };
        pg_op(2, &mut op)?;
        if op.n <= c_int::from(cap) {
            unsafe { *decided.add(k) = true };
            return Ok(op.n);
        }
    }
    Ok(-1)
}
struct ProbeSkipsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    info: &'a0 CScanPgInfo,
    part: *const CSiftPart,
    pp: &'a1 CPartPreds,
    zones: &'a2 [*const SiftZone],
    g0: u32,
    g: u32,
    exceptions: &'a3 [bool],
    decided: &'a4 mut [bool],
}
unsafe fn probe_skips(
    ProbeSkipsArgs {
        rel,
        s,
        info,
        part,
        pp,
        zones,
        g0,
        g,
        exceptions,
        decided,
    }: ProbeSkipsArgs<'_, '_, '_, '_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        if pp.sq.is_null() {
            return Ok(true);
        }
        for (k, &sqk) in (sift_pg_base::guard::opt_slice(pp.sq, info.npreds.max(0) as usize))
            .iter()
            .enumerate()
        {
            if sqk.is_null() || decided[k] || exceptions[k] {
                continue;
            }
            sift_scan_pg_stat(STAT_SKIP_PROBED, 1);
            let no_nulls = !zones[k].is_null() && (*zones[k].add((g - g0) as usize)).nnull == 0;
            let sv = skip_probe_one(rel, s, part, pp.skip, sqk, g, no_nulls)?;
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
struct GranuleRuledOutArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    info: &'a0 CScanPgInfo,
    schema: *const CSiftColSchema,
    pin: *mut CSiftF2PartPin,
    pp: &'a1 CPartPreds,
    dir: *const CGranuleDesc,
    zones: &'a2 [*const SiftZone],
    g0: u32,
    g: u32,
    exc: *const CVariantExcSummary,
    nexc: c_int,
    tix: *const c_void,
    decided: &'a3 mut [bool],
    exceptions: &'a4 mut [bool],
}
unsafe fn granule_ruled_out(
    GranuleRuledOutArgs {
        rel,
        s,
        info,
        schema,
        pin,
        pp,
        dir,
        zones,
        g0,
        g,
        exc,
        nexc,
        tix,
        decided,
        exceptions,
    }: GranuleRuledOutArgs<'_, '_, '_, '_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        let part = (*pin).part;
        let bridge_miss = sift_f2_scan_bridge_granule_miss(s, pp.cd_map, g, tix.cast());
        let router_miss = !bridge_miss
            && !info.router.is_null()
            && !sift_scope_router_wants(info.router.cast(), (*part).hdr.part_gen, g);
        if bridge_miss || router_miss {
            if router_miss {
                sift_scan_pg_gran_stat(s, GSTAT_PRUNED_ROUTER, 1);
            }
            if !info.bridge_seen.is_null() {
                *info.bridge_seen += 1;
            }
            return Ok(true);
        }
        let np = info.npreds.max(0) as usize;
        if pp.npatch > 0 || pp.nexc > 0 {
            for (k, p) in sift_pg_base::guard::opt_slice(info.preds, np)
                .iter()
                .enumerate()
            {
                let mut has_exc = pp.npatch > 0 && sift_f2_exc_has(pp.patch, pp.npatch, g, p.col);
                if !has_exc && pp.nexc > 0 && p.op != COL_CMP_KEY_EXISTS {
                    has_exc = exc_blocks_pred_op(
                        rel,
                        pin,
                        part,
                        schema,
                        p,
                        pp.exc,
                        ExcBlocksPredOpArgs::new(pp.nexc, g),
                    )?;
                }
                exceptions[k] = has_exc;
            }
        }
        let nrows = if dir.is_null() {
            0
        } else {
            u32::from((*dir.add(g as usize)).nrows)
        };
        let mut zone_skip = false;
        for k in 0..np {
            if zone_skip || zones[k].is_null() {
                continue;
            }
            let (p, z) = (&*info.preds.add(k), &*zones[k].add((g - g0) as usize));
            let col_def = &*(*schema).cols.add(p.col as usize);
            let pset = info.psets.cast::<crate::host::CSiftPredSet>().add(k);
            let zv = sift_f2_zone_verdict(
                core::ptr::from_ref(col_def).cast(),
                core::ptr::from_ref(p).cast(),
                z,
                nrows,
                exceptions[k],
                pset.cast(),
            );
            zone_skip = zv == ZoneVerdict::ZNone;
            decided[k] = zv == ZoneVerdict::ZAll;
        }
        if !zone_skip && info.nzones > 0 {
            let mut zop = CScanOp {
                rel,
                s,
                schema,
                pin,
                g,
                u0: u64::from(nrows),
                p0: exc.cast_mut().cast(),
                n: nexc,
                ..Default::default()
            };
            pg_op(13, &mut zop)?;
            zone_skip = zop.b0;
        }
        if !zone_skip && pp.dm_use && !pp.daymask.is_null() {
            let mut dm_op = CScanOp {
                pp: core::ptr::from_ref(pp).cast_mut(),
                ..Default::default()
            };
            sift_scan_pg_misc_cb(13, &mut dm_op);
            let dm_col = dm_op.k;
            if !sift_f2_exc_has(pp.patch, pp.npatch, g, dm_col)
                && !sift_f2_exc_has(pp.exc, pp.nexc, g, dm_col)
                && !sift_daymask_overlaps(pp.daymask.cast(), g, pp.dm_lo, pp.dm_hi)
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
        if sift_f2_scan_tid_granule_miss(s, pp.cd_map, g, tix.cast()) {
            sift_scan_pg_gran_stat(s, GSTAT_PRUNED_TID, 1);
            return Ok(true);
        }
        if !probe_skips(ProbeSkipsArgs {
            rel,
            s,
            info,
            part,
            pp,
            zones,
            g0,
            g,
            exceptions,
            decided,
        })? {
            return Ok(true);
        }
        if info.ndyn_preds > 0 {
            let gm = sift_cdi_map_granule(pp.cd_map.cast(), g);
            let mut dop = CScanOp {
                rel,
                s,
                schema,
                pin,
                g,
                p0: gm.cast_mut().cast(),
                ..Default::default()
            };
            pg_op(14, &mut dop)?;
            if dop.n == SIFT_STORE_PRUNE_ZONE {
                sift_scan_pg_stat(STAT_ZONE_SKIPPED, 1);
                sift_scan_pg_gran_stat(s, GSTAT_PRUNED_ZONE, 1);
                return Ok(true);
            }
            if dop.n == SIFT_STORE_PRUNE_SKIP {
                sift_scan_pg_gran_stat(s, GSTAT_PRUNED_SKIP, 1);
                return Ok(true);
            }
        }
        Ok(false)
    }
}
struct ScanGranulesArgs {
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    schema: *const CSiftColSchema,
    pin: *mut CSiftF2PartPin,
    pp: *const CPartPreds,
    g0: u32,
    g1: u32,
    px: *const sift_abi::HostPendingIndex,
    snap: *mut sift_abi::HostSnap,
}
unsafe fn scan_granules(
    ScanGranulesArgs {
        rel,
        s,
        schema,
        pin,
        pp,
        g0,
        g1,
        px,
        snap,
    }: ScanGranulesArgs,
) -> Result<(), SiftError> {
    unsafe {
        let (part, dir, ppr) = ((*pin).part, (*pin).gdir, &*pp);
        let info = CScanPgInfo::load(s);
        let mut need_tix = CScanOp {
            s,
            px,
            ..Default::default()
        };
        sift_scan_pg_misc_cb(6, &mut need_tix);
        let tix = if need_tix.b0 {
            let mut top = CScanOp {
                rel,
                pin,
                k: -1,
                ..Default::default()
            };
            pg_op(12, &mut top)?;
            top.p0
        } else {
            ptr::null_mut()
        };
        let np = info.npreds.max(1) as usize;
        let mut zones = vec![ptr::null::<SiftZone>(); np];
        for k in 0..info.npreds.max(0) as usize {
            let col = (*info.preds.add(k)).col;
            let mut zop = CScanOp {
                rel,
                pin,
                k: col,
                ..Default::default()
            };
            pg_op(12, &mut zop)?;
            zones[k] = if zop.p0.is_null() {
                ptr::null()
            } else {
                zop.p0.cast::<SiftZone>().add(g0 as usize)
            };
        }
        let bound_zones = if !info.bound.is_null() {
            let bcol = *info.sink_leaves.add(info.bound_sink_leaf as usize);
            let mut bop = CScanOp {
                rel,
                pin,
                k: bcol,
                ..Default::default()
            };
            pg_op(12, &mut bop)?;
            bop.p0.cast::<SiftZone>()
        } else {
            ptr::null()
        };
        let _gcx_guard = ExactCxGuard::new(info.cx, c"sift f2 granule")?;
        let gcx = _gcx_guard.0;
        let mut win_dec = vec![false; SIFT_PF_WINDOW_GRANULES * np];
        let mut win_exc = vec![false; SIFT_PF_WINDOW_GRANULES * np];
        let mut win = CGranuleWindow {
            skipped: [false; SIFT_PF_WINDOW_GRANULES],
            decided: win_dec.as_mut_ptr(),
            exceptions: win_exc.as_mut_ptr(),
            base: g0,
            end: g0,
        };
        let mut offer_zones = vec![ptr::null::<SiftZone>(); np];
        let mut offer_exc = vec![false; np];
        let mut cand = [0u16; SIFT_GRANULE_ROWS / (SIFT_NULL_SPARSE_MAX_DIV as usize) + 1];
        for g in g0..g1 {
            check_interrupts()?;
            let tix_g = if tix.is_null() {
                ptr::null()
            } else {
                (tix.cast::<u8>().add((g as usize) * 24)).cast()
            };
            let pend_hit = sift_f2_pending_granule(ppr.cd_map, g, px, tix_g);
            let mask = if info.flag(FLG_HAS_ROW_MASK) {
                let mut mop = CScanOp {
                    s,
                    g,
                    ..Default::default()
                };
                sift_scan_pg_misc_cb(10, &mut mop);
                mop.p0.cast::<u64>()
            } else {
                ptr::null()
            };
            if g == win.end && info.preloaded.is_null() {
                {
                    let _mg = McxtRestoreGuard::switch_to(gcx.cast());
                    let wn = (if g == g0 {
                        SIFT_PF_FIRST_GRANULES
                    } else {
                        SIFT_PF_WINDOW_GRANULES as u32
                    })
                    .min(g1 - g);
                    win.base = g;
                    win.end = g + wn;
                    win_dec.fill(false);
                    win_exc.fill(false);
                    for i in 0..wn as usize {
                        win.skipped[i] = granule_ruled_out(GranuleRuledOutArgs {
                            rel,
                            s,
                            info: &info,
                            schema,
                            pin,
                            pp: ppr,
                            dir,
                            zones: &zones,
                            g0,
                            g: g + i as u32,
                            exc: ppr.exc,
                            nexc: ppr.nexc,
                            tix,
                            decided: &mut win_dec[i * np..(i + 1) * np],
                            exceptions: &mut win_exc[i * np..(i + 1) * np],
                        })?;
                    }
                }
                pg_mcxt_reset(gcx.cast());
                let mut pfop = CScanOp {
                    rel,
                    s,
                    pin,
                    pp: pp.cast_mut(),
                    schema,
                    g0,
                    snap,
                    px,
                    p0: zones.as_ptr().cast_mut().cast(),
                    p1: bound_zones.cast_mut().cast(),
                    p2: (&raw mut win).cast(),
                    p3: tix,
                    p4: offer_zones.as_mut_ptr().cast(),
                    p5: offer_exc.as_mut_ptr().cast(),
                    ..Default::default()
                };
                pg_op(15, &mut pfop)?;
            }
            let wi = if info.preloaded.is_null() {
                (g - win.base) as usize
            } else {
                0
            };
            if win.skipped[wi] {
                continue;
            }
            if !info.preloaded.is_null() && !bound_zones.is_null() {
                let bcol = *info.sink_leaves.add(info.bound_sink_leaf as usize);
                let bexc = sift_f2_exc_has(ppr.exc, ppr.nexc, g, bcol);
                if sift_f2_bound_excludes(info.bound, bound_zones.add(g as usize), bexc) {
                    sift_scan_pg_gran_stat(s, GSTAT_PRUNED_ZONE, 1);
                    continue;
                }
            }
            if info.flag(FLG_SURVEY) {
                sift_scan_pg_gran_stat(s, GSTAT_SURVEY, 1);
                continue;
            }
            if !mask.is_null() {
                let mut eop = CScanOp {
                    p0: mask.cast_mut().cast(),
                    n: c_int::from((*dir.add(g as usize)).nrows),
                    b0: true,
                    ..Default::default()
                };
                sift_scan_pg_misc_cb(11, &mut eop);
                if eop.b1 {
                    sift_scan_pg_gran_stat(s, GSTAT_PRUNED_TID, 1);
                    continue;
                }
            }
            let mut dvop = CScanOp {
                rel,
                pin,
                k: -2,
                g,
                ..Default::default()
            };
            pg_op(12, &mut dvop)?;
            let dg = dvop.p0;
            if mask.is_null() && info.flag(FLG_HAS_PINWIN) {
                let mut pwop = CScanOp {
                    rel,
                    s,
                    schema,
                    pin,
                    pp: pp.cast_mut(),
                    g,
                    p0: win_dec[wi * np..].as_mut_ptr().cast(),
                    px,
                    snap,
                    ..Default::default()
                };
                pg_op(16, &mut pwop)?;
                if pwop.b0 {
                    if !dg.is_null() && *dg.cast::<u16>() > 0 {
                        sift_scan_pg_gran_stat(
                            s,
                            GSTAT_DIRTY,
                            u64::from((*dir.add(g as usize)).nrows),
                        );
                    }
                    sift_scan_pg_gran_stat(s, GSTAT_SCANNED, 1);
                    continue;
                }
            }
            let outer_cx = cur_mcxt();
            {
                let _mg = McxtRestoreGuard::switch_to(gcx.cast());
                let mut mop = CScanOp {
                    cx: gcx.cast(),
                    ..Default::default()
                };
                pg_op(17, &mut mop)?;
                let dec_src = if !info.preloaded.is_null() && !(*info.preloaded).decided.is_null() {
                    (*info.preloaded).decided
                } else {
                    win_dec[wi * np..].as_ptr()
                };
                let decided_buf = pg_alloc_in(gcx.cast(), np, false)?;
                ptr::copy_nonoverlapping(dec_src.cast::<u8>(), decided_buf, np);
                let exc_ptr: *const bool = if info.preloaded.is_null() {
                    win_exc[wi * np..].as_ptr()
                } else {
                    let ep = pg_alloc_in(gcx.cast(), np, true)?.cast::<bool>();
                    if ppr.npatch > 0 || ppr.nexc > 0 {
                        for (k, p) in
                            sift_pg_base::guard::opt_slice(info.preds, info.npreds.max(0) as usize)
                                .iter()
                                .enumerate()
                        {
                            let mut he =
                                ppr.npatch > 0 && sift_f2_exc_has(ppr.patch, ppr.npatch, g, p.col);
                            if !he && ppr.nexc > 0 && p.op != COL_CMP_KEY_EXISTS {
                                he = {
                                    let __a = ExcBlocksPredOpArgs::new(ppr.nexc, g);
                                    exc_blocks_pred_op(rel, pin, part, schema, p, ppr.exc, __a)
                                }?;
                            }
                            *ep.add(k) = he;
                        }
                    }
                    ep
                };
                sift_scan_pg_stat(STAT_READ, 1);
                let ncand = if !info.preloaded.is_null() {
                    -1
                } else if !info.cands.is_null() {
                    sift_point_cands_rows(
                        info.cands.cast(),
                        g,
                        cand.as_mut_ptr(),
                        cand.len() as i32,
                    )
                } else {
                    let gdp = if dir.is_null() {
                        ptr::null()
                    } else {
                        dir.add(g as usize)
                    };
                    scan_sparse_rows_impl(ScanSparseRowsImplArgs {
                        rel,
                        s,
                        schema,
                        part,
                        gd: gdp,
                        exceptions: exc_ptr,
                        decided: decided_buf.cast(),
                        rows: cand.as_mut_ptr(),
                    })?
                };
                if ncand >= 0 {
                    sift_scan_pg_stat(STAT_SPARSE, 1);
                }
                let mut lg: CSiftLazyGranule = FromZeros::new_zeroed();
                if !info.preloaded.is_null() {
                    lg = *(*info.preloaded).granule;
                } else {
                    let mut lop = CScanOp {
                        rel,
                        part,
                        g,
                        p0: dir.add(g as usize).cast(),
                        lg: &raw mut lg,
                        ..Default::default()
                    };
                    pg_op(10, &mut lop)?;
                    sift_scan_pg_gran_stat(s, GSTAT_BYTES_COMP, u64::from(lg.prefix_len));
                }
                scan_run_granule_impl(ScanRunGranuleImplArgs {
                    rel,
                    s,
                    schema,
                    part,
                    pp,
                    dg,
                    px,
                    snap,
                    gcx: gcx.cast(),
                    g,
                    lg: &raw mut lg,
                    decided: decided_buf.cast(),
                    exceptions: exc_ptr,
                    mask,
                    ncand,
                    cand: cand.as_ptr(),
                    pend_hit,
                    stride_zone: ptr::null(),
                    outer_cx,
                })?;
            }
            pg_mcxt_reset(gcx.cast());
        }
        Ok(())
    }
}
pub(crate) struct ScanSpanImplArgs {
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) s: *mut sift_abi::HostF2Scan,
    pub(crate) schema: *const CSiftColSchema,
    pub(crate) pin: *mut CSiftF2PartPin,
    pub(crate) pp: *const CPartPreds,
    pub(crate) lo: u32,
    pub(crate) hi: u32,
    pub(crate) px: *const sift_abi::HostPendingIndex,
    pub(crate) snap: *mut sift_abi::HostSnap,
}
pub(crate) unsafe fn scan_span_impl(
    ScanSpanImplArgs {
        rel,
        s,
        schema,
        pin,
        pp,
        lo,
        hi,
        px,
        snap,
    }: ScanSpanImplArgs,
) -> Result<(), SiftError> {
    unsafe {
        let info = CScanPgInfo::load(s);
        if info.cands.is_null() {
            return scan_granules(ScanGranulesArgs {
                rel,
                s,
                schema,
                pin,
                pp,
                g0: lo,
                g1: hi,
                px,
                snap,
            });
        }
        let spans =
            expand_point_cand_spans(lo, hi, |at| sift_point_cands_next(info.cands.cast(), at));
        for (a, b) in spans {
            scan_granules(ScanGranulesArgs {
                rel,
                s,
                schema,
                pin,
                pp,
                g0: a,
                g1: b,
                px,
                snap,
            })?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn scan_span(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    schema: *const CSiftColSchema,
    pin: *mut CSiftF2PartPin,
    pp: *const CPartPreds,
    lo: u32,
    hi: u32,
    px: *const sift_abi::HostPendingIndex,
    snap: *mut sift_abi::HostSnap,
) {
    run_pg(rel, || unsafe {
        scan_span_impl(ScanSpanImplArgs {
            rel,
            s,
            schema,
            pin,
            pp,
            lo,
            hi,
            px,
            snap,
        })
    });
}
unsafe fn price_filter(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    info: &CScanPgInfo,
    pin: *mut CSiftF2PartPin,
    pp: &CPartPreds,
    schema: &CSiftColSchema,
) -> Result<(), SiftError> {
    if info.flag(FLG_AF_SEEN_ANY) || info.npreds <= 0 {
        return Ok(());
    }
    let np = info.npreds as usize;
    let mut init = vec![CConjunctInit::default(); np];
    let mut read_op = CScanOp {
        s,
        p0: init.as_mut_ptr().cast(),
        b0: false,
        ..Default::default()
    };
    pg_op(20, &mut read_op)?;
    let ng = unsafe { (*(*pin).part).hdr.ngranules } as usize;
    for (k, slot) in init.iter_mut().enumerate().take(np) {
        let p = unsafe { &*info.preds.add(k) };
        let mut dop = CScanOp {
            p0: unsafe { pp.cf.add(k) }.cast(),
            ..Default::default()
        };
        unsafe { sift_scan_pg_misc_cb(9, &mut dop) };
        let has_dict = dop.b1;
        let is_int_eq = !has_dict
            && p.op == COL_CMP_EQ
            && unsafe { (*schema.cols.add(p.col as usize)).store } == SIFT_COLS_INT;
        let esel = if is_int_eq {
            let mut zop = CScanOp {
                rel,
                pin,
                k: p.col,
                ..Default::default()
            };
            pg_op(12, &mut zop)?;
            if zop.p0.is_null() {
                1.0
            } else {
                let zs = unsafe { crate::guard::opt_slice(zop.p0.cast::<SiftZone>(), ng) };
                let pairs: Vec<(i64, i64, u32)> = zs
                    .iter()
                    .map(|z| (z.min_bits as i64, z.max_bits as i64, z.flags))
                    .collect();
                eq_pass_selectivity(&pairs)
            }
        } else {
            1.0
        };
        let (pass, cpu) = price_filter_prior(PriceFilterPriorArgs {
            has_dict,
            dict_matches: dop.u0 as u32,
            dict_maybe: dop.u1 as u32,
            dict_n: dop.u2 as u32,
            is_int_eq,
            cur_pass: slot.pass_prior,
            cur_cpu: slot.cpu_ns_row,
            eq_sel: esel,
        });
        slot.pass_prior = pass;
        slot.cpu_ns_row = cpu;
    }
    let mut set_op = CScanOp {
        s,
        p0: init.as_mut_ptr().cast(),
        b0: true,
        ..Default::default()
    };
    pg_op(20, &mut set_op)
}
pub(crate) struct PartOpenSlotImplArgs {
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) s: *mut sift_abi::HostF2Scan,
    pub(crate) slot: *mut CSiftCdiMapSlot,
    pub(crate) schema: *const CSiftColSchema,
    pub(crate) e: *const CSiftPartitionEntry,
    pub(crate) tv: *const CSiftPartTailView,
    pub(crate) ver: u64,
    pub(crate) pin: *mut CSiftF2PartPin,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) only_g: u32,
    pub(crate) cx: *mut CPartCx,
}
pub(crate) unsafe fn part_open_slot_impl(
    PartOpenSlotImplArgs {
        rel,
        s,
        slot,
        schema,
        e,
        tv,
        ver,
        pin,
        snap,
        only_g,
        cx,
    }: PartOpenSlotImplArgs,
) -> Result<bool, SiftError> {
    unsafe {
        let patched = !tv.is_null() && (*tv).has_col_delta;
        let cxr = &mut *cx;
        cxr.pin = pin;
        {
            let mut cd_map = ptr::null();
            cxr.pp.exc = sift_cdi_pin_exceptions(SiftCdiPinExceptionsArgs {
                s,
                slot,
                rel,
                schema,
                e,
                tv,
                ver,
                pin,
                snap,
                only_g,
                nexc: &raw mut cxr.pp.nexc,
                map_out: &mut cd_map,
            });
            cxr.pp.cd_map = cd_map.cast();
            cxr.pp.patch = sift_cdi_part_patches(s, cd_map, schema, &raw mut cxr.pp.npatch);
        }
        if !(scan_part_preds_impl(
            rel,
            s,
            schema,
            (*pin).part,
            cxr.pp.exc,
            cxr.pp.nexc,
            &raw mut cxr.pp,
        )?) {
            sift_scan_pg_stat(STAT_PART_PRUNED, 1);
            return Ok(false);
        }
        let mut sop = CScanOp {
            rel,
            s,
            pin,
            pp: &raw mut cxr.pp,
            ..Default::default()
        };
        pg_op(21, &mut sop)?;
        let info = CScanPgInfo::load(s);
        price_filter(rel, s, &info, pin, &cxr.pp, &*(schema))?;
        if info.npreds > 0 && info.flag(FLG_HAS_PART_SINK) {
            let mut psop = CScanOp {
                s,
                desc: info.part,
                b1: false,
                ..Default::default()
            };
            pg_op(22, &mut psop)?;
        }
        let info2 = CScanPgInfo::load(s);
        sift_scan_pg_set(s, 1, usize::from(info2.flag(FLG_TIDS_UNNEEDED) && !patched));
        let mut ptop = CScanOp {
            rel,
            s,
            schema,
            pin,
            b0: patched,
            p1: (&raw mut cxr.pc).cast(),
            ..Default::default()
        };
        pg_op(23, &mut ptop)?;
        sift_scan_pg_set(s, 3, ptop.p0 as usize);
        Ok(true)
    }
}
pub unsafe extern "C" fn part_open_slot(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    slot: *mut CSiftCdiMapSlot,
    schema: *const CSiftColSchema,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    pin: *mut CSiftF2PartPin,
    snap: *mut sift_abi::HostSnap,
    only_g: u32,
    cx: *mut CPartCx,
) -> bool {
    run_pg_out(rel, false, || unsafe {
        part_open_slot_impl(PartOpenSlotImplArgs {
            rel,
            s,
            slot,
            schema,
            e,
            tv,
            ver,
            pin,
            snap,
            only_g,
            cx,
        })
    })
}
pub unsafe extern "C" fn part_open(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    schema: *const CSiftColSchema,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    pin: *mut CSiftF2PartPin,
    snap: *mut sift_abi::HostSnap,
    only_g: u32,
    cx: *mut CPartCx,
) -> bool {
    unsafe {
        part_open_slot(
            rel,
            s,
            ptr::null_mut(),
            schema,
            e,
            tv,
            ver,
            pin,
            snap,
            only_g,
            cx,
        )
    }
}
