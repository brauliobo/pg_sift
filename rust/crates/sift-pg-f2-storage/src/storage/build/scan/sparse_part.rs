use crate::f2::storage::abi::base::{
    CGranuleDesc, CSecDirEntry, CVariantExcSummary, SEC_GRANULES, SEC_TID_INDEX, SEC_VARIANT_EXC, SEC_ZONES,
    SIFT_PART_FLAG_INLINE_STREAM,
};
use crate::f2::storage::abi::structs::{
    CSiftColSchema, CSiftF2Rel, CSiftPart, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::exec_gran::scan_sparse_rows_impl;
use crate::f2::storage::build::scan::op_dispatch::{scan_init_read_page, scan_mask_empty, scan_needs_tix};
use crate::f2::storage::build::scan::sparse_gran::scan_run_granule_impl;
use crate::f2::storage::build::scan::types::{
    CPartPreds, CScanPgInfo, CSiftF2GranOffer, CSiftLazyGranule, ExactCxGuard, FLG_AF_SEEN_ANY, FLG_BOUND_ACTIVE,
    FLG_HAS_GRAN_SINK, FLG_HAS_PART_DICT_SINK, FLG_HAS_PART_SINK, FLG_HAS_ROW_MASK, FLG_HAS_ZONE_SINK, FLG_SURVEY,
    FLG_TID_RANGE, FLG_TIDS_UNNEEDED, GSTAT_AIO_BATCHES, GSTAT_AIO_BLOCKS, GSTAT_PRUNED_DICT, GSTAT_PRUNED_SEARCH,
    GSTAT_PRUNED_TID, GSTAT_PRUNED_ZONE, GSTAT_SURVEY, MIN_PREFETCH_PAGES, SIFT_COLS_STR, SIFT_NULL_SPARSE_MAX_DIV,
    SIFT_PF_MAX_GAP_PAGES, SIFT_SKIP_ALL_MATCH, SIFT_SKIP_PRUNE, STAT_PART_PRUNED, STAT_PARTS_READ, STAT_PREFETCHED,
    STAT_READ, STAT_SKIP_PROBED, STAT_SPARSE, STAT_ZONE_SKIPPED, ensure_part_cx_guard, exc_blocks_pred_op,
    row_mask_for_granule, scan_pg_set, sift_scan_pg_gran_stat, sift_scan_pg_stat, skip_probe_one,
};
use crate::f2::storage::build::scan::{cur_mcxt, scan_part_preds_impl, sift_f2_bound_excludes};
use crate::f2::storage::col_delta::check_interrupts;
use crate::f2::storage::col_delta::srv_scan::{
    sift_cdi_map_exceptions, sift_cdi_map_granule, sift_cdi_map_remaps, sift_cdi_scan_begin_part,
};
use crate::f2::storage::common::pg_mcxt_reset;
use crate::f2::storage::cube::scope::sift_scope_router_part_granules;
use crate::f2::storage::l0::delvec::CDvGran;
use crate::f2::storage::l0::delvec::dv_exports::sift_dv_granule;
use crate::f2::storage::l0::zone_verdict::{SiftZone, ZoneVerdict, sift_f2_zone_verdict};
use crate::f2::storage::part::base::api::{
    sift_part_section, sift_r3_part_read_section, sift_r3_part_read_section_bytes,
};
use crate::f2::storage::part::pin_scan::sift_f2_exc_has;
use crate::f2::storage::part::prune::sift_f2_time_window_leaf;
use crate::f2::storage::part::skip_probe::{CSkipQuery, CSkipReader};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr::{self, from_ref};
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostF2Scan, HostPendingIndex, HostRel, HostSnap};
use sift_f2_l0::scan_algo::{coalesce_prefetch_pages, sparse_pred_eval_order};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_table::types::CSiftColDeltaPartMap;
const SPARSE_PART_MAX_GRANULES: usize = 8;
use crate::f2::consts::{INVALID_BLK, SEC_GRANULE_TSTRIDE, SIFT_GVIS_HEAP};
pub use sift_pg_col::host::types::CTidIndexEntry;
fn point_zone(
    rel: &HostRel,
    part: &CSiftPart,
    zs: Option<&CSecDirEntry>,
    col: c_int,
    g: u32,
    out: &mut SiftZone,
) -> Result<bool, SiftError> {
    let Some(zs) = zs else {
        return Ok(false);
    };
    if col < 0 {
        return Ok(false);
    }
    let hdr = &part.hdr();
    if (col as u32) >= u32::from(hdr.ncols)
        || zs.len != (u64::from(hdr.ncols) * u64::from(hdr.ngranules) * size_of::<SiftZone>() as u64)
    {
        return Ok(false);
    }
    let off = ((col as u64) * u64::from(hdr.ngranules) + u64::from(g)) * size_of::<SiftZone>() as u64;
    unsafe {
        sift_r3_part_read_section_bytes(
            rel,
            sift_pg_col::host::types::OpenPart::borrow(part)?,
            &*zs,
            off,
            sift_pg_base::guard::opt_slice_mut(core::ptr::from_mut(out).cast(), size_of::<SiftZone>()),
        )?;
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn ensure_exc<'a>(
    rel: &HostRel,
    s: &HostF2Scan,
    cd_map: Option<&CSiftColDeltaPartMap>,
    schema: &CSiftColSchema,
    part: &CSiftPart,
    _cx: McxtRef<'a>,
    exc_loaded: &mut bool,
    exc: &mut &'a [CVariantExcSummary],
) -> Result<(), SiftError> {
    if *exc_loaded {
        return Ok(());
    }
    unsafe {
        let section =
            sift_r3_part_read_section(sift_pg_col::host::types::PartReader::borrow(rel, part)?, SEC_VARIANT_EXC)?;
        let len = section.as_ref().map_or(0, |bytes| bytes.len() as u64);
        let raw = section.map_or(core::ptr::null_mut::<core::ffi::c_void>(), |bytes| bytes.into_raw().cast());
        let mut nexc = if raw.is_null() { 0 } else { (len as usize / size_of::<CVariantExcSummary>()) as i32 };
        let entries = sift_pg_base::guard::opt_slice(raw.cast(), nexc as usize);
        let ptr = sift_cdi_map_exceptions(s, cd_map, schema, entries, &mut nexc);
        *exc = sift_pg_base::guard::opt_slice(ptr, nexc.max(0) as usize);
    }
    *exc_loaded = true;
    Ok(())
}
fn sparse_prefetch_granules(
    rel: &HostRel,
    s: &HostF2Scan,
    survey: bool,
    part: &CSiftPart,
    gds: &[CGranuleDesc],
    surv: &[usize],
) -> Result<(), SiftError> {
    let gs = unsafe { sift_part_section(part, SEC_GRANULES).as_ref() };
    let Some(gs) = gs else {
        return Ok(());
    };
    if survey
        || (part.hdr().flags & SIFT_PART_FLAG_INLINE_STREAM) != 0
        || !part.remote.is_null()
        || !part.wide.is_null()
        || surv.is_empty()
    {
        return Ok(());
    }
    let (gs_off, payload) = (gs.off, SIFT_PAGE_PAYLOAD as u64);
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
    super::op_dispatch::scan_prefetch_pages(rel, part, &pages[..np])?;
    sift_scan_pg_stat(STAT_PREFETCHED, np as u64);
    sift_scan_pg_gran_stat(s, GSTAT_AIO_BATCHES, 1);
    sift_scan_pg_gran_stat(s, GSTAT_AIO_BLOCKS, np as u64);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sparse_part_scan_impl(
    rel: &HostRel,
    s: &HostF2Scan,
    f: &CSiftF2Rel,
    schema: &CSiftColSchema,
    e: &CSiftPartitionEntry,
    tv: Option<&CSiftPartTailView>,
    ver: u64,
    d: &CSiftPartDesc,
    px: Option<&HostPendingIndex>,
    snap: Option<&HostSnap>,
) -> Result<bool, SiftError> {
    unsafe {
        let info = CScanPgInfo::load(s);
        if info.router.is_null()
            || d.ngranules == 0
            || !info.preloaded.is_null()
            || !info.cands.is_null()
            || info.ndyn_preds > 0
            || (info.npreds == 0 && (info.flag(FLG_HAS_PART_DICT_SINK) || info.flag(FLG_HAS_ZONE_SINK)))
        {
            return Ok(false);
        }
        if (crate::host::bindings().crt.sift_cache_limit_bytes)() > 0
            && super::op_dispatch_ops::scan_pin_is_cached(rel, d)?
        {
            return Ok(false);
        }
        let mut gids = [0u32; SPARSE_PART_MAX_GRANULES];
        let ng = sift_scope_router_part_granules(
            info.router.cast(),
            d.part_gen,
            d.ngranules,
            gids.as_mut_ptr(),
            SPARSE_PART_MAX_GRANULES as u32,
        );
        if ng as usize > SPARSE_PART_MAX_GRANULES {
            return Ok(false);
        }
        if ng == 0 {
            return Ok(true);
        }
        let (_rg, Some(part_cx)) = ensure_part_cx_guard(s, true)? else {
            return Ok(false);
        };
        pg_mcxt_reset(part_cx.as_ptr());
        let _mg = sift_pg_base::pg::PgMcxtGuard::switch(part_cx.as_ptr());
        let part = super::op_dispatch_ops::scan_part_open_desc(rel, d, e.part_id as u32, part_cx)?;
        scan_init_read_page(part);
        let part: &CSiftPart = part;
        let zs = sift_part_section(part, SEC_ZONES).as_ref();
        let ts = if scan_needs_tix(s, px) { sift_part_section(part, SEC_TID_INDEX).as_ref() } else { None };
        let patched = tv.is_some_and(|t| t.has_col_delta);
        let mut exc_loaded = sift_part_section(part, SEC_VARIANT_EXC).is_null() && !patched;
        let mut exc: &[CVariantExcSummary] = &[];
        let np = info.npreds.max(1) as usize;
        let mut gds = [CGranuleDesc::default(); SPARSE_PART_MAX_GRANULES];
        let mut tix = [CTidIndexEntry { tid_min: 0, tid_max: 0, blk_bloom: 0 }; SPARSE_PART_MAX_GRANULES];
        let mut has_tix = [false; SPARSE_PART_MAX_GRANULES];
        let mut decided = vec![false; SPARSE_PART_MAX_GRANULES * np];
        let mut exceptions = vec![false; SPARSE_PART_MAX_GRANULES * np];
        let mut pred_z = vec![SiftZone { min_bits: 0, max_bits: 0, nnull: 0, flags: 0 }; SPARSE_PART_MAX_GRANULES * np];
        let mut has_pred_z = vec![false; SPARSE_PART_MAX_GRANULES * np];
        let mut surv = Vec::with_capacity(SPARSE_PART_MAX_GRANULES);
        let mut pp: CPartPreds = FromZeros::new_zeroed();
        scan_pg_set(s, 2, from_ref(d) as usize);
        scan_pg_set(s, 1, 0);
        let snap_ptr = snap.map_or(ptr::null_mut(), HostSnap::as_ptr);
        let px_ptr = px.map_or(ptr::null_mut(), HostPendingIndex::as_ptr).cast_const();
        pp.cd_map = sift_cdi_scan_begin_part(s, None, rel, schema, e, tv, ver, part, snap).cast();
        let cd_map = pp.cd_map.cast::<CSiftColDeltaPartMap>().as_ref();
        sift_scan_pg_stat(STAT_PARTS_READ, 1);
        for i in 0..ng as usize {
            gds[i] = super::op_dispatch_ops::scan_part_read_gdesc(rel, part, gids[i])?;
        }
        let ngu = ng as usize;
        super::op_dispatch_ops::scan_sparse_preload_zones(
            rel,
            part,
            zs,
            schema,
            s,
            &gids[..ngu],
            &mut pred_z,
            &mut has_pred_z,
        )?;
        let zone_by_leaf = if info.nzones > 0 {
            super::op_dispatch_ops::scan_prune_preload_zones(rel, s, part, zs)?
        } else {
            ptr::null_mut()
        };
        let zbl_opt = (!zone_by_leaf.is_null())
            .then(|| sift_pg_base::guard::opt_slice(zone_by_leaf.cast_const(), usize::from(part.hdr().ncols)));
        let zone_excl = if info.nzones > 0
            && ng >= 8
            && let Some(zbl) = zbl_opt
        {
            ensure_exc(rel, s, cd_map, schema, part, part_cx, &mut exc_loaded, &mut exc)?;
            super::op_dispatch_ops::scan_zones_filter_batch(
                rel,
                s,
                schema,
                part,
                zs,
                zbl,
                &gids[..ngu],
                &gds[..ngu],
                exc,
            )?
        } else {
            ptr::null()
        };
        let sv = crate::f2::storage::abi::ColSchemaRef::from_ref(schema);
        let ord = sparse_pred_eval_order(info.npreds.max(0) as usize, |k| {
            let col = (*info.preds.add(k)).col as usize;
            sv.col(col).is_some_and(|c| c.store == SIFT_COLS_STR)
        });
        let has_rm = info.flag(FLG_HAS_ROW_MASK);
        for i in 0..ngu {
            check_interrupts()?;
            let g = gids[i];
            let nr = usize::from(gds[i].nrows);
            if let Some(mask) = row_mask_for_granule(s, has_rm, g, nr)
                && scan_mask_empty(mask, nr)
            {
                sift_scan_pg_gran_stat(s, GSTAT_PRUNED_TID, 1);
                continue;
            }
            if info.flag(FLG_BOUND_ACTIVE) {
                let bcol = *info.sink_leaves.add(info.bound_sink_leaf as usize);
                let mut bz = SiftZone { min_bits: 0, max_bits: 0, nnull: 0, flags: 0 };
                if point_zone(rel, part, zs, bcol, g, &mut bz)? {
                    ensure_exc(rel, s, cd_map, schema, part, part_cx, &mut exc_loaded, &mut exc)?;
                    let bexc = sift_f2_exc_has(exc.as_ptr(), exc.len() as c_int, g, bcol);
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
                    ensure_exc(rel, s, cd_map, schema, part, part_cx, &mut exc_loaded, &mut exc)?;
                    super::op_dispatch_ops::scan_zones_exclude_part(
                        rel,
                        s,
                        schema,
                        part,
                        zs,
                        zbl_opt,
                        g,
                        u32::from(gds[i].nrows),
                        exc,
                    )?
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
                    has_pred_z[i * np + k] = point_zone(rel, part, zs, col, g, &mut pred_z[i * np + k])?;
                }
                if !has_pred_z[i * np + k] {
                    continue;
                }
                let Some(col_def) = sv.col(col as usize) else {
                    continue;
                };
                let pset = info.psets.cast::<crate::host::CSiftPredSet>().add(k);
                let zv = sift_f2_zone_verdict(
                    from_ref(col_def).cast(),
                    from_ref(p).cast(),
                    &pred_z[i * np + k],
                    u32::from(gds[i].nrows),
                    false,
                    pset.cast(),
                );
                if zv == ZoneVerdict::ZNone || zv == ZoneVerdict::ZAll {
                    ensure_exc(rel, s, cd_map, schema, part, part_cx, &mut exc_loaded, &mut exc)?;
                    let he = if patched {
                        sift_f2_exc_has(exc.as_ptr(), exc.len() as c_int, g, col)
                    } else {
                        exc_blocks_pred_op(rel, None, part, schema, p, exc, g)?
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
            if let Some(ts) = ts
                && ts.len == u64::from(part.hdr().ngranules) * size_of::<CTidIndexEntry>() as u64
            {
                sift_r3_part_read_section_bytes(
                    rel,
                    sift_pg_col::host::types::OpenPart::borrow(part)?,
                    &*ts,
                    u64::from(g) * size_of::<CTidIndexEntry>() as u64,
                    sift_pg_base::guard::opt_slice_mut(
                        (&raw mut tix[i]).cast(),
                        (size_of::<CTidIndexEntry>()) as usize,
                    ),
                )?;
                has_tix[i] = true;
                let remaps = sift_cdi_map_remaps(cd_map, g);
                if (crate::host::bindings().agg.sift_f2_bridge_granule_excluded)(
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
                    && (crate::host::bindings().agg.sift_f2_tid_range_excludes)(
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
        ensure_exc(rel, s, cd_map, schema, part, part_cx, &mut exc_loaded, &mut exc)?;
        if !exc.is_empty() {
            for &i in &surv {
                let g = gids[i];
                for (k, p) in sift_pg_base::guard::opt_slice(info.preds, info.npreds.max(0) as usize).iter().enumerate()
                {
                    let he = if patched {
                        sift_f2_exc_has(exc.as_ptr(), exc.len() as c_int, g, p.col)
                    } else {
                        exc_blocks_pred_op(rel, None, part, schema, p, exc, g)?
                    };
                    exceptions[i * np + k] = he;
                    if he {
                        decided[i * np + k] = false;
                    }
                }
            }
        }
        pp.exc = if exc.is_empty() { ptr::null() } else { exc.as_ptr() };
        pp.nexc = exc.len() as c_int;
        if !scan_part_preds_impl(rel, s, schema, part, exc, &mut pp)? {
            sift_scan_pg_stat(STAT_PART_PRUNED, 1);
            sift_scan_pg_gran_stat(s, GSTAT_PRUNED_DICT, surv.len() as u64);
            return Ok(true);
        }
        if !info.flag(FLG_AF_SEEN_ANY) {
            super::op_dispatch_ops::scan_seed_filter(rel, part, d, s)?;
        }
        if info.npreds > 0 && info.flag(FLG_HAS_PART_SINK) {
            let _ = super::op_dispatch_ops::scan_call_part_sink(s, Some(d), false)?;
        }
        let info2 = CScanPgInfo::load(s);
        scan_pg_set(s, 1, usize::from(info2.flag(FLG_TIDS_UNNEEDED)));
        let mut stride_pred: c_int = -1;
        if info.npreds > 0 && !sift_part_section(part, SEC_GRANULE_TSTRIDE).is_null() {
            let stride_leaf = f.spec.time_cols[0] - 1;
            let (mut use_st, mut slo, mut shi) = (false, 0i64, 0i64);
            if stride_leaf >= 0
                && sift_f2_time_window_leaf(stride_leaf, info.preds, info.npreds, &mut use_st, &mut slo, &mut shi)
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
        if let Some(skip_ref) = pp.skip.cast::<CSkipReader>().as_mut() {
            let mut kept = Vec::with_capacity(surv.len());
            for &i in &surv {
                let g = gids[i];
                let mut ok = true;
                for (k, &sqk) in sift_pg_base::guard::opt_slice(pp.sq, info.npreds.max(0) as usize).iter().enumerate() {
                    if let Some(sq_ref) = sqk.cast::<CSkipQuery>().as_mut()
                        && !decided[i * np + k]
                        && !exceptions[i * np + k]
                    {
                        sift_scan_pg_stat(STAT_SKIP_PROBED, 1);
                        let sv = skip_probe_one(
                            rel,
                            s,
                            part,
                            skip_ref,
                            sq_ref,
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
        sparse_prefetch_granules(rel, s, info.flag(FLG_SURVEY), part, &gds, &surv)?;
        let mut dv: *mut c_void = ptr::null_mut();
        let mut dv_loaded = d.dv_blk == INVALID_BLK;
        let gcx = ExactCxGuard::new(McxtRef::from_raw(info.cx), c"sift f2 granule")?;
        let mut oz = vec![ptr::null::<SiftZone>(); np];
        let mut oe = vec![false; np];
        let mut cand = [0u16; SIFT_GRANULE_ROWS / (SIFT_NULL_SPARSE_MAX_DIV as usize) + 1];
        let mut gdec = vec![false; np];
        for &i in &surv {
            check_interrupts()?;
            let g = gids[i];
            let mask = row_mask_for_granule(s, has_rm, g, usize::from(gds[i].nrows));
            let tix_ptr = if has_tix[i] { (&raw const tix[i]).cast() } else { ptr::null() };
            let pend_hit = (crate::host::bindings().agg.sift_f2_pending_granule)(pp.cd_map, g, px_ptr, tix_ptr);
            if !dv_loaded {
                dv = super::op_dispatch_ops::scan_read_part_dv(rel, part, d, e.part_id as u32)?.cast();
                dv_loaded = true;
            }
            let dg = if dv.is_null() { None } else { sift_dv_granule(dv.cast(), g).cast::<CDvGran>().as_ref() };
            if mask.is_none() && info.flag(FLG_HAS_GRAN_SINK) && info.bridge.is_null() {
                for k in 0..info.npreds.max(0) as usize {
                    if !has_pred_z[i * np + k] {
                        let col = (*info.preds.add(k)).col;
                        has_pred_z[i * np + k] = point_zone(rel, part, zs, col, g, &mut pred_z[i * np + k])?;
                    }
                    oz[k] = if has_pred_z[i * np + k] { &pred_z[i * np + k] } else { ptr::null() };
                    oe[k] = exceptions[i * np + k];
                }
                let offer = CSiftF2GranOffer {
                    rel: rel.as_ptr(),
                    part,
                    desc: from_ref(d).cast(),
                    schema: from_ref(schema).cast(),
                    g,
                    gd: &gds[i],
                    dead: dg.map_or(ptr::null(), |x| from_ref(x).cast()),
                    snap: snap_ptr,
                    preds: info.preds.cast(),
                    psets: info.psets.cast(),
                    npreds: info.npreds,
                    decided: decided[i * np..].as_ptr(),
                    zones: oz.as_ptr(),
                    exceptions: oe.as_ptr(),
                    pend_hit,
                    patch: sift_cdi_map_granule(pp.cd_map.cast(), g).cast(),
                    patch_attno: ptr::null(),
                    px: px_ptr,
                    vis: SIFT_GVIS_HEAP as u32,
                    phys: ptr::null(),
                    rows_pass: false,
                };
                if super::op_dispatch_ops::scan_call_gran_sink(s, &offer)? {
                    continue;
                }
            }
            let sz_opt =
                (stride_pred >= 0 && gds[i].data_len > BLCKSZ as u32 && has_pred_z[i * np + stride_pred as usize])
                    .then(|| &pred_z[i * np + stride_pred as usize]);
            let gold = McxtRef::from_raw(cur_mcxt());
            {
                let _mg = sift_pg_base::pg::PgMcxtGuard::switch(gcx.as_ptr());
                super::op_dispatch_ops::scan_cfstr_memo_open(gcx.as_mcxt())?;
                gdec.copy_from_slice(&decided[i * np..(i + 1) * np]);
                sift_scan_pg_stat(STAT_READ, 1);
                let ncand = scan_sparse_rows_impl(
                    rel,
                    s,
                    schema,
                    part,
                    Some(&gds[i]),
                    &exceptions[i * np..(i + 1) * np],
                    &mut gdec,
                    &mut cand,
                )?;
                if ncand >= 0 {
                    sift_scan_pg_stat(STAT_SPARSE, 1);
                }
                let mut lg: CSiftLazyGranule = FromZeros::new_zeroed();
                super::op_dispatch_ops::scan_lazy_granule_open_desc(rel, part, g, &gds[i], &mut lg)?;
                scan_run_granule_impl(
                    rel,
                    s,
                    schema,
                    part,
                    &pp,
                    dg,
                    px,
                    snap,
                    gcx.as_mcxt(),
                    g,
                    &mut lg,
                    &mut gdec,
                    &exceptions[i * np..(i + 1) * np],
                    mask,
                    ncand,
                    &mut cand,
                    pend_hit,
                    sz_opt,
                    gold,
                )?;
            }
            gcx.reset();
        }
        Ok(true)
    }
}
