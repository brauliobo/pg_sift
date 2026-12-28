use crate::f2::storage::abi::base::{
    CGranuleDesc, CSecDirEntry, CVariantExcSummary, SEC_GRANULES, SEC_TID_INDEX, SEC_VARIANT_EXC,
    SEC_ZONES, SIFT_PART_FLAG_INLINE_STREAM,
};
use crate::f2::storage::abi::structs::{
    CSiftColSchema, CSiftF2Rel, CSiftPart, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::exec_gran::{ScanSparseRowsImplArgs, scan_sparse_rows_impl};
use crate::f2::storage::build::scan::sparse_gran::{ScanRunGranuleImplArgs, scan_run_granule_impl};
use crate::f2::storage::build::scan::types::{
    CPartPreds, CScanOp, CScanPgInfo, CSiftF2GranOffer, CSiftLazyGranule, ExactCxGuard,
    ExcBlocksPredOpArgs, FLG_AF_SEEN_ANY, FLG_BOUND_ACTIVE, FLG_HAS_GRAN_SINK,
    FLG_HAS_PART_DICT_SINK, FLG_HAS_PART_SINK, FLG_HAS_ZONE_SINK, FLG_SURVEY, FLG_TID_RANGE,
    FLG_TIDS_UNNEEDED, GSTAT_AIO_BATCHES, GSTAT_AIO_BLOCKS, GSTAT_PRUNED_DICT, GSTAT_PRUNED_SEARCH,
    GSTAT_PRUNED_TID, GSTAT_PRUNED_ZONE, GSTAT_SURVEY, MIN_PREFETCH_PAGES, SIFT_COLS_STR,
    SIFT_NULL_SPARSE_MAX_DIV, SIFT_PF_MAX_GAP_PAGES, SIFT_SKIP_ALL_MATCH, SIFT_SKIP_PRUNE,
    STAT_PART_PRUNED, STAT_PARTS_READ, STAT_PREFETCHED, STAT_READ, STAT_SKIP_PROBED, STAT_SPARSE,
    STAT_ZONE_SKIPPED, exc_blocks_pred_op, pg_op, row_mask_for_granule, sift_scan_pg_gran_stat,
    sift_scan_pg_misc_cb, sift_scan_pg_set, sift_scan_pg_stat, skip_probe_one,
};
use crate::f2::storage::build::scan::{cur_mcxt, scan_part_preds_impl, sift_f2_bound_excludes};
use crate::f2::storage::col_delta::srv_scan::{
    SiftCdiScanBeginPartArgs, sift_cdi_map_exceptions, sift_cdi_map_granule, sift_cdi_map_remaps,
    sift_cdi_scan_begin_part,
};
use crate::f2::storage::col_delta::{
    McxtRestoreGuard, check_interrupts, sift_r3_host_alloc_exact_cx,
};
use crate::f2::storage::common::{pg_alloc_in, pg_mcxt_reset};
use crate::f2::storage::cube::scope::sift_scope_router_part_granules;
use crate::f2::storage::l0::delvec::dv_exports::sift_dv_granule;
use crate::f2::storage::l0::zone_verdict::{SiftZone, ZoneVerdict, sift_f2_zone_verdict};
use crate::f2::storage::part::base::read::{
    sift_part_section, sift_r3_part_read_section, sift_r3_part_read_section_bytes,
};
use crate::f2::storage::part::pin_scan::sift_f2_exc_has;
use crate::f2::storage::part::prune::sift_f2_time_window_leaf;
use crate::host::{sift_cache_limit_bytes, sift_f2_pending_granule};
use crate::host::{sift_f2_bridge_granule_excluded, sift_f2_tid_range_excludes};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_l0::scan_algo::{coalesce_prefetch_pages, sparse_pred_eval_order};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
const SPARSE_PART_MAX_GRANULES: usize = 8;
use crate::f2::consts::{INVALID_BLK, SEC_GRANULE_TSTRIDE, SIFT_GVIS_HEAP};
pub use sift_pg_col::host::types::CTidIndexEntry;
unsafe fn point_zone(
    rel: *mut HostRel,
    part: *const CSiftPart,
    zs: *const CSecDirEntry,
    col: c_int,
    g: u32,
    out: &mut SiftZone,
) -> Result<bool, SiftError> {
    unsafe {
        if zs.is_null() || col < 0 {
            return Ok(false);
        }
        let hdr = &(*part).hdr;
        if (col as u32) >= u32::from(hdr.ncols) || { (*zs).len }
            != (u64::from(hdr.ncols) * u64::from(hdr.ngranules) * size_of::<SiftZone>() as u64)
        {
            return Ok(false);
        }
        let off =
            ((col as u64) * u64::from(hdr.ngranules) + u64::from(g)) * size_of::<SiftZone>() as u64;
        let mut eb = SiftErrBuf::default();
        let st = sift_r3_part_read_section_bytes(
            rel,
            part,
            zs,
            off,
            size_of::<SiftZone>() as u64,
            core::ptr::from_mut(out).cast(),
            &mut eb,
        );
        sift_pg_base::pg::error::check_status(st, &eb)?;
        Ok(true)
    }
}
struct EnsureExcArgs<'a1, 'a2> {
    exc: &'a1 mut *const CVariantExcSummary,
    nexc: &'a2 mut c_int,
}
unsafe fn ensure_exc(
    rel: *mut HostRel,
    s: *mut sift_abi::HostF2Scan,
    cd_map: *const c_void,
    schema: *const CSiftColSchema,
    part: *const CSiftPart,
    exc_loaded: &mut bool,
    EnsureExcArgs { exc, nexc }: EnsureExcArgs<'_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        if *exc_loaded {
            return Ok(());
        }
        let (raw, len) = {
            let (mut l, mut r, mut eb) = (0u64, ptr::null_mut(), SiftErrBuf::default());
            let st = sift_r3_part_read_section(rel, part, SEC_VARIANT_EXC, &mut l, &mut r, &mut eb);
            sift_pg_base::pg::error::check_status(st, &eb)?;
            (r, l)
        };
        *exc = raw.cast();
        *nexc = if raw.is_null() {
            0
        } else {
            (len as usize / size_of::<CVariantExcSummary>()) as i32
        };
        *exc = sift_cdi_map_exceptions(s, cd_map.cast(), schema, *exc, nexc);
        *exc_loaded = true;
        Ok(())
    }
}
unsafe fn sparse_prefetch_granules(
    rel: *mut HostRel,
    s: *mut sift_abi::HostF2Scan,
    info: &CScanPgInfo,
    part: *const CSiftPart,
    gds: &[CGranuleDesc],
    surv: &[usize],
) -> Result<(), SiftError> {
    unsafe {
        let gs = sift_part_section(part, SEC_GRANULES);
        let p = &*part;
        if info.flag(FLG_SURVEY)
            || gs.is_null()
            || (p.hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0
            || !p.remote.is_null()
            || !p.wide.is_null()
            || surv.is_empty()
        {
            return Ok(());
        }
        let (gs_off, payload) = ((*gs).off, SIFT_PAGE_PAYLOAD as u64);
        let mut ranges = [(0u64, 0u64); SPARSE_PART_MAX_GRANULES];
        let mut nr = 0usize;
        for &idx in surv.iter().take(SPARSE_PART_MAX_GRANULES) {
            let gd = &gds[idx];
            if gd.data_len == 0 {
                continue;
            }
            let first = (gs_off + gd.data_off) / payload;
            let last = (gs_off + gd.data_off + u64::from(gd.data_len) - 1) / payload;
            ranges[nr] = (first, last);
            nr += 1;
        }
        let mut pages = [0u64; SPARSE_PART_MAX_GRANULES * 16];
        let np = coalesce_prefetch_pages(&ranges[..nr], SIFT_PF_MAX_GAP_PAGES, &mut pages);
        if np < MIN_PREFETCH_PAGES {
            return Ok(());
        }
        let mut op = CScanOp {
            rel,
            part,
            p0: pages.as_ptr().cast_mut().cast(),
            n: np as i32,
            ..Default::default()
        };
        pg_op(53, &mut op)?;
        sift_scan_pg_stat(STAT_PREFETCHED, np as u64);
        sift_scan_pg_gran_stat(s, GSTAT_AIO_BATCHES, 1);
        sift_scan_pg_gran_stat(s, GSTAT_AIO_BLOCKS, np as u64);
        Ok(())
    }
}
pub(crate) struct SparsePartScanImplArgs {
    pub(crate) rel: *mut HostRel,
    pub(crate) s: *mut sift_abi::HostF2Scan,
    pub(crate) f: *const CSiftF2Rel,
    pub(crate) schema: *const CSiftColSchema,
    pub(crate) e: *const CSiftPartitionEntry,
    pub(crate) tv: *const CSiftPartTailView,
    pub(crate) ver: u64,
    pub(crate) d: *const CSiftPartDesc,
    pub(crate) px: *const sift_abi::HostPendingIndex,
    pub(crate) snap: *mut sift_abi::HostSnap,
}
pub(crate) unsafe fn sparse_part_scan_impl(
    SparsePartScanImplArgs {
        rel,
        s,
        f,
        schema,
        e,
        tv,
        ver,
        d,
        px,
        snap,
    }: SparsePartScanImplArgs,
) -> Result<bool, SiftError> {
    unsafe {
        let info = CScanPgInfo::load(s);
        let desc = &*d;
        if info.router.is_null()
            || desc.ngranules == 0
            || !info.preloaded.is_null()
            || !info.cands.is_null()
            || info.ndyn_preds > 0
            || (info.npreds == 0
                && (info.flag(FLG_HAS_PART_DICT_SINK) || info.flag(FLG_HAS_ZONE_SINK)))
        {
            return Ok(false);
        }
        if sift_cache_limit_bytes() > 0 {
            let mut cop = CScanOp {
                rel,
                desc: d,
                ..Default::default()
            };
            pg_op(56, &mut cop)?;
            if cop.b0 {
                return Ok(false);
            }
        }
        let mut gids = [0u32; SPARSE_PART_MAX_GRANULES];
        let ng = sift_scope_router_part_granules(
            info.router.cast(),
            desc.part_gen,
            desc.ngranules,
            gids.as_mut_ptr(),
            SPARSE_PART_MAX_GRANULES as u32,
        );
        if ng as usize > SPARSE_PART_MAX_GRANULES {
            return Ok(false);
        }
        if ng == 0 {
            return Ok(true);
        }
        let mut part_cx = info.part_cx;
        if part_cx.is_null() {
            let mut eb = SiftErrBuf::default();
            let st = sift_r3_host_alloc_exact_cx(
                info.cx,
                c"sift f2 scan part".as_ptr(),
                &mut part_cx,
                &mut eb,
            );
            sift_pg_base::pg::error::check_status(st, &eb)?;
            sift_scan_pg_set(s, 6, part_cx as usize);
        }
        struct ResetGuard(*mut c_void);
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                unsafe { pg_mcxt_reset(self.0.cast()) };
            }
        }
        pg_mcxt_reset(part_cx);
        let _rg = ResetGuard(part_cx.cast());
        let _mg = McxtRestoreGuard::switch_to(part_cx);
        let mut pop = CScanOp {
            rel,
            desc: d,
            e,
            ..Default::default()
        };
        pg_op(47, &mut pop)?;
        let part = pop.p0.cast::<CSiftPart>();
        let zs = sift_part_section(part, SEC_ZONES);
        let mut need_tix = CScanOp {
            s,
            px,
            ..Default::default()
        };
        sift_scan_pg_misc_cb(6, &mut need_tix);
        let ts = if need_tix.b0 {
            sift_part_section(part, SEC_TID_INDEX)
        } else {
            ptr::null()
        };
        let patched = !tv.is_null() && (*tv).has_col_delta;
        let mut exc_loaded = sift_part_section(part, SEC_VARIANT_EXC).is_null() && !patched;
        let mut exc: *const CVariantExcSummary = ptr::null();
        let mut nexc: c_int = 0;
        let np = info.npreds.max(1) as usize;
        let mut gds = [CGranuleDesc::default(); SPARSE_PART_MAX_GRANULES];
        let mut tix = [CTidIndexEntry {
            tid_min: 0,
            tid_max: 0,
            blk_bloom: 0,
        }; SPARSE_PART_MAX_GRANULES];
        let mut has_tix = [false; SPARSE_PART_MAX_GRANULES];
        let mut decided = vec![false; SPARSE_PART_MAX_GRANULES * np];
        let mut exceptions = vec![false; SPARSE_PART_MAX_GRANULES * np];
        let mut pred_z = vec![
            SiftZone {
                min_bits: 0,
                max_bits: 0,
                nnull: 0,
                flags: 0
            };
            SPARSE_PART_MAX_GRANULES * np
        ];
        let mut has_pred_z = vec![false; SPARSE_PART_MAX_GRANULES * np];
        let mut surv = Vec::with_capacity(SPARSE_PART_MAX_GRANULES);
        let mut pp: CPartPreds = FromZeros::new_zeroed();
        sift_scan_pg_set(s, 2, d as usize);
        sift_scan_pg_set(s, 1, 0);
        pp.cd_map = sift_cdi_scan_begin_part(SiftCdiScanBeginPartArgs {
            s,
            slot: ptr::null_mut(),
            rel,
            schema,
            e,
            tv,
            snap_manifest_ver: ver,
            part,
            snap,
        })
        .cast();
        sift_scan_pg_stat(STAT_PARTS_READ, 1);
        let mut rpop = CScanOp {
            part,
            ..Default::default()
        };
        sift_scan_pg_misc_cb(8, &mut rpop);
        for i in 0..ng as usize {
            let mut gdop = CScanOp {
                rel,
                part,
                g: gids[i],
                p0: (&raw mut gds[i]).cast(),
                ..Default::default()
            };
            pg_op(48, &mut gdop)?;
        }
        let mut zpop = CScanOp {
            rel,
            part,
            schema,
            s,
            p0: zs.cast_mut().cast(),
            p1: gids.as_ptr().cast_mut().cast(),
            n: ng as i32,
            p2: pred_z.as_mut_ptr().cast(),
            p3: has_pred_z.as_mut_ptr().cast(),
            ..Default::default()
        };
        pg_op(49, &mut zpop)?;
        let zone_by_leaf = if info.nzones > 0 {
            let mut pzp = CScanOp {
                rel,
                s,
                part,
                p0: zs.cast_mut().cast(),
                ..Default::default()
            };
            pg_op(50, &mut pzp)?;
            pzp.p2
        } else {
            ptr::null_mut()
        };
        let make_zone_op = |ex_p: *const CVariantExcSummary, nex: c_int| CScanOp {
            rel,
            s,
            schema,
            part,
            p0: zs.cast_mut().cast(),
            p1: zone_by_leaf,
            p5: ex_p.cast_mut().cast(),
            k: nex,
            ..Default::default()
        };
        let zone_excl = if info.nzones > 0 && ng >= 8 && !zone_by_leaf.is_null() {
            ensure_exc(
                rel,
                s,
                pp.cd_map,
                schema,
                part,
                &mut exc_loaded,
                EnsureExcArgs {
                    exc: &mut exc,
                    nexc: &mut nexc,
                },
            )?;
            let mut fbop = make_zone_op(exc, nexc);
            fbop.p2 = gids.as_ptr().cast_mut().cast();
            fbop.p3 = gds.as_ptr().cast_mut().cast();
            fbop.n = ng as i32;
            pg_op(51, &mut fbop)?;
            fbop.p4.cast::<bool>()
        } else {
            ptr::null()
        };
        let ord = sparse_pred_eval_order(info.npreds.max(0) as usize, |k| {
            let col = (*info.preds.add(k)).col as usize;
            (*(*schema).cols.add(col)).store == SIFT_COLS_STR
        });
        for i in 0..ng as usize {
            check_interrupts()?;
            let g = gids[i];
            let mask = row_mask_for_granule(&info, s, g);
            if !mask.is_null() {
                let mut eop = CScanOp {
                    p0: mask.cast_mut().cast(),
                    n: c_int::from(gds[i].nrows),
                    b0: true,
                    ..Default::default()
                };
                sift_scan_pg_misc_cb(11, &mut eop);
                if eop.b1 {
                    sift_scan_pg_gran_stat(s, GSTAT_PRUNED_TID, 1);
                    continue;
                }
            }
            if info.flag(FLG_BOUND_ACTIVE) {
                let bcol = *info.sink_leaves.add(info.bound_sink_leaf as usize);
                let mut bz = SiftZone {
                    min_bits: 0,
                    max_bits: 0,
                    nnull: 0,
                    flags: 0,
                };
                if point_zone(rel, part, zs, bcol, g, &mut bz)? {
                    ensure_exc(
                        rel,
                        s,
                        pp.cd_map,
                        schema,
                        part,
                        &mut exc_loaded,
                        EnsureExcArgs {
                            exc: &mut exc,
                            nexc: &mut nexc,
                        },
                    )?;
                    let bexc = sift_f2_exc_has(exc, nexc, g, bcol);
                    if sift_f2_bound_excludes(info.bound, &bz, bexc) {
                        sift_scan_pg_stat(STAT_ZONE_SKIPPED, 1);
                        sift_scan_pg_gran_stat(s, GSTAT_PRUNED_ZONE, 1);
                        continue;
                    }
                }
            }
            if info.nzones > 0 {
                let zex = if !zone_excl.is_null() {
                    *zone_excl.add(i)
                } else {
                    ensure_exc(
                        rel,
                        s,
                        pp.cd_map,
                        schema,
                        part,
                        &mut exc_loaded,
                        EnsureExcArgs {
                            exc: &mut exc,
                            nexc: &mut nexc,
                        },
                    )?;
                    let mut exop = make_zone_op(exc, nexc);
                    exop.g = g;
                    exop.n = c_int::from(gds[i].nrows);
                    exop.p2 = exc.cast_mut().cast();
                    pg_op(52, &mut exop)?;
                    exop.b0
                };
                if zex {
                    sift_scan_pg_stat(STAT_ZONE_SKIPPED, 1);
                    sift_scan_pg_gran_stat(s, GSTAT_PRUNED_ZONE, 1);
                    continue;
                }
            }
            let mut skip = false;
            for &k in &ord {
                if skip {
                    break;
                }
                let p = &*info.preds.add(k);
                let col = p.col;
                if !has_pred_z[i * np + k] {
                    has_pred_z[i * np + k] =
                        point_zone(rel, part, zs, col, g, &mut pred_z[i * np + k])?;
                }
                if !has_pred_z[i * np + k] {
                    continue;
                }
                let col_def = &*(*schema).cols.add(col as usize);
                let pset = info.psets.cast::<crate::host::CSiftPredSet>().add(k);
                let zv = sift_f2_zone_verdict(
                    core::ptr::from_ref(col_def).cast(),
                    core::ptr::from_ref(p).cast(),
                    &pred_z[i * np + k],
                    u32::from(gds[i].nrows),
                    false,
                    pset.cast(),
                );
                if zv == ZoneVerdict::ZNone || zv == ZoneVerdict::ZAll {
                    ensure_exc(
                        rel,
                        s,
                        pp.cd_map,
                        schema,
                        part,
                        &mut exc_loaded,
                        EnsureExcArgs {
                            exc: &mut exc,
                            nexc: &mut nexc,
                        },
                    )?;
                    let he = if patched {
                        sift_f2_exc_has(exc, nexc, g, col)
                    } else {
                        exc_blocks_pred_op(
                            rel,
                            ptr::null_mut(),
                            part,
                            schema,
                            p,
                            exc,
                            ExcBlocksPredOpArgs { nexc, g },
                        )?
                    };
                    exceptions[i * np + k] = he;
                    if !he {
                        skip = zv == ZoneVerdict::ZNone;
                        decided[i * np + k] = zv == ZoneVerdict::ZAll;
                    }
                }
            }
            if skip {
                sift_scan_pg_stat(STAT_ZONE_SKIPPED, 1);
                sift_scan_pg_gran_stat(s, GSTAT_PRUNED_ZONE, 1);
                continue;
            }
            if !ts.is_null()
                && (*ts).len
                    == u64::from((*part).hdr.ngranules) * size_of::<CTidIndexEntry>() as u64
            {
                let mut teb = SiftErrBuf::default();
                let tst = sift_r3_part_read_section_bytes(
                    rel,
                    part,
                    ts,
                    u64::from(g) * size_of::<CTidIndexEntry>() as u64,
                    size_of::<CTidIndexEntry>() as u64,
                    (&raw mut tix[i]).cast(),
                    &mut teb,
                );
                sift_pg_base::pg::error::check_status(tst, &teb)?;
                has_tix[i] = true;
                let remaps = sift_cdi_map_remaps(pp.cd_map.cast(), g);
                if sift_f2_bridge_granule_excluded(
                    info.bridge,
                    remaps,
                    tix[i].tid_min,
                    tix[i].tid_max,
                    tix[i].blk_bloom,
                ) {
                    sift_scan_pg_gran_stat(s, GSTAT_PRUNED_SEARCH, 1);
                    if !info.bridge_skipped.is_null() {
                        *info.bridge_skipped += 1;
                    }
                    continue;
                }
                if !info.bridge_seen.is_null() {
                    *info.bridge_seen += 1;
                }
                if info.flag(FLG_TID_RANGE)
                    && sift_f2_tid_range_excludes(
                        info.tid_lo,
                        info.tid_hi,
                        remaps,
                        tix[i].tid_min,
                        tix[i].tid_max,
                    )
                {
                    sift_scan_pg_gran_stat(s, GSTAT_PRUNED_TID, 1);
                    continue;
                }
            } else if !info.bridge_seen.is_null() {
                *info.bridge_seen += 1;
            }
            if surv.len() < SPARSE_PART_MAX_GRANULES {
                surv.push(i);
            }
        }
        if surv.is_empty() {
            return Ok(true);
        }
        ensure_exc(
            rel,
            s,
            pp.cd_map,
            schema,
            part,
            &mut exc_loaded,
            EnsureExcArgs {
                exc: &mut exc,
                nexc: &mut nexc,
            },
        )?;
        if nexc > 0 {
            for &i in &surv {
                let g = gids[i];
                for (k, p) in
                    sift_pg_base::guard::opt_slice(info.preds, info.npreds.max(0) as usize)
                        .iter()
                        .enumerate()
                {
                    let he = if patched {
                        sift_f2_exc_has(exc, nexc, g, p.col)
                    } else {
                        exc_blocks_pred_op(
                            rel,
                            ptr::null_mut(),
                            part,
                            schema,
                            p,
                            exc,
                            ExcBlocksPredOpArgs { nexc, g },
                        )?
                    };
                    exceptions[i * np + k] = he;
                    if he {
                        decided[i * np + k] = false;
                    }
                }
            }
        }
        pp.exc = exc;
        pp.nexc = nexc;
        if !scan_part_preds_impl(rel, s, schema, part, exc, nexc, &raw mut pp)? {
            sift_scan_pg_stat(STAT_PART_PRUNED, 1);
            sift_scan_pg_gran_stat(s, GSTAT_PRUNED_DICT, surv.len() as u64);
            return Ok(true);
        }
        if !info.flag(FLG_AF_SEEN_ANY) {
            let mut sop = CScanOp {
                rel,
                part,
                desc: d,
                s,
                ..Default::default()
            };
            pg_op(58, &mut sop)?;
        }
        if info.npreds > 0 && info.flag(FLG_HAS_PART_SINK) {
            let mut psop = CScanOp {
                s,
                desc: d,
                b1: false,
                ..Default::default()
            };
            pg_op(22, &mut psop)?;
        }
        let info2 = CScanPgInfo::load(s);
        sift_scan_pg_set(s, 1, usize::from(info2.flag(FLG_TIDS_UNNEEDED) && !patched));
        let mut stride_pred: c_int = -1;
        if info.npreds > 0 && !sift_part_section(part, SEC_GRANULE_TSTRIDE).is_null() {
            let stride_leaf = (*f).spec.time_cols[0] - 1;
            let (mut use_st, mut slo, mut shi) = (false, 0i64, 0i64);
            if stride_leaf >= 0
                && sift_f2_time_window_leaf(
                    stride_leaf,
                    info.preds,
                    info.npreds,
                    &mut use_st,
                    &mut slo,
                    &mut shi,
                )
                && use_st
            {
                pp.stride_leaf = stride_leaf;
                pp.stride_lo = slo;
                pp.stride_hi = shi;
                for k in 0..info.npreds as usize {
                    if (*info.preds.add(k)).col == stride_leaf {
                        stride_pred = k as i32;
                    }
                }
            }
        }
        if !pp.skip.is_null() {
            let mut kept = Vec::with_capacity(surv.len());
            for &i in &surv {
                let g = gids[i];
                let mut ok = true;
                for (k, &sqk) in sift_pg_base::guard::opt_slice(pp.sq, info.npreds.max(0) as usize)
                    .iter()
                    .enumerate()
                {
                    if !sqk.is_null() && !decided[i * np + k] && !exceptions[i * np + k] {
                        sift_scan_pg_stat(STAT_SKIP_PROBED, 1);
                        let sv = skip_probe_one(
                            rel,
                            s,
                            part,
                            pp.skip,
                            sqk,
                            g,
                            has_pred_z[i * np + k] && pred_z[i * np + k].nnull == 0,
                        )?;
                        if sv == SIFT_SKIP_PRUNE {
                            ok = false;
                            break;
                        }
                        if sv == SIFT_SKIP_ALL_MATCH {
                            decided[i * np + k] = true;
                        }
                    }
                }
                if ok {
                    kept.push(i);
                }
            }
            surv = kept;
        }
        if surv.is_empty() {
            return Ok(true);
        }
        if info.flag(FLG_SURVEY) {
            sift_scan_pg_gran_stat(s, GSTAT_SURVEY, surv.len() as u64);
            return Ok(true);
        }
        sparse_prefetch_granules(rel, s, &info, part, &gds, &surv)?;
        let mut dv: *mut c_void = ptr::null_mut();
        let mut dv_loaded = desc.dv_blk == INVALID_BLK;
        let _gcx_guard = ExactCxGuard::new(info.cx, c"sift f2 granule")?;
        let gcx = _gcx_guard.0;
        let mut oz = vec![ptr::null::<SiftZone>(); np];
        let mut oe = vec![false; np];
        let mut cand = [0u16; SIFT_GRANULE_ROWS / (SIFT_NULL_SPARSE_MAX_DIV as usize) + 1];
        for &i in &surv {
            check_interrupts()?;
            let g = gids[i];
            let mask = row_mask_for_granule(&info, s, g);
            let tix_ptr = if has_tix[i] {
                (&raw const tix[i]).cast()
            } else {
                ptr::null()
            };
            let pend_hit = sift_f2_pending_granule(pp.cd_map, g, px, tix_ptr);
            if !dv_loaded {
                let mut dvop = CScanOp {
                    rel,
                    part,
                    desc: d,
                    e,
                    ..Default::default()
                };
                pg_op(54, &mut dvop)?;
                dv = dvop.p0;
                dv_loaded = true;
            }
            let dg = if dv.is_null() {
                ptr::null()
            } else {
                sift_dv_granule(dv.cast(), g).cast()
            };
            if mask.is_null() && info.flag(FLG_HAS_GRAN_SINK) && info.bridge.is_null() {
                for k in 0..info.npreds.max(0) as usize {
                    if !has_pred_z[i * np + k] {
                        let col = (*info.preds.add(k)).col;
                        has_pred_z[i * np + k] =
                            point_zone(rel, part, zs, col, g, &mut pred_z[i * np + k])?;
                    }
                    oz[k] = if has_pred_z[i * np + k] {
                        &pred_z[i * np + k]
                    } else {
                        ptr::null()
                    };
                    oe[k] = exceptions[i * np + k];
                }
                let offer = CSiftF2GranOffer {
                    rel,
                    part,
                    desc: d.cast(),
                    schema: schema.cast(),
                    g,
                    gd: &gds[i],
                    dead: dg,
                    snap,
                    preds: info.preds.cast(),
                    psets: info.psets,
                    npreds: info.npreds,
                    decided: decided[i * np..].as_ptr(),
                    zones: oz.as_ptr(),
                    exceptions: oe.as_ptr(),
                    pend_hit,
                    patch: sift_cdi_map_granule(pp.cd_map.cast(), g).cast(),
                    patch_attno: ptr::null(),
                    px,
                    vis: SIFT_GVIS_HEAP as u32,
                    phys: ptr::null(),
                    rows_pass: false,
                };
                let mut gso = CScanOp {
                    s,
                    p0: (&raw const offer).cast_mut().cast(),
                    ..Default::default()
                };
                pg_op(55, &mut gso)?;
                if gso.b0 {
                    continue;
                }
            }
            let szp = if stride_pred >= 0
                && gds[i].data_len > BLCKSZ as u32
                && has_pred_z[i * np + stride_pred as usize]
            {
                &pred_z[i * np + stride_pred as usize] as *const SiftZone
            } else {
                ptr::null()
            };
            let gold = cur_mcxt();
            {
                let _mg = McxtRestoreGuard::switch_to(gcx.cast());
                let mut mop = CScanOp {
                    cx: gcx.cast(),
                    ..Default::default()
                };
                pg_op(17, &mut mop)?;
                let gdec = pg_alloc_in(gcx.cast(), np, false)?.cast::<bool>();
                ptr::copy_nonoverlapping(decided[i * np..].as_ptr(), gdec, np);
                sift_scan_pg_stat(STAT_READ, 1);
                let ncand = scan_sparse_rows_impl(ScanSparseRowsImplArgs {
                    rel,
                    s,
                    schema,
                    part,
                    gd: &gds[i],
                    exceptions: exceptions[i * np..].as_ptr(),
                    decided: gdec,
                    rows: cand.as_mut_ptr(),
                })?;
                if ncand >= 0 {
                    sift_scan_pg_stat(STAT_SPARSE, 1);
                }
                let mut lg: CSiftLazyGranule = FromZeros::new_zeroed();
                let mut lop = CScanOp {
                    rel,
                    part,
                    g,
                    p0: (&raw const gds[i]).cast_mut().cast(),
                    lg: &raw mut lg,
                    ..Default::default()
                };
                pg_op(10, &mut lop)?;
                scan_run_granule_impl(ScanRunGranuleImplArgs {
                    rel,
                    s,
                    schema,
                    part,
                    pp: &pp,
                    dg,
                    px,
                    snap,
                    gcx: gcx.cast(),
                    g,
                    lg: &raw mut lg,
                    decided: gdec,
                    exceptions: exceptions[i * np..].as_ptr(),
                    mask,
                    ncand,
                    cand: cand.as_ptr(),
                    pend_hit,
                    stride_zone: szp,
                    outer_cx: gold,
                })?;
            }
            pg_mcxt_reset(gcx.cast());
        }
        Ok(true)
    }
}
