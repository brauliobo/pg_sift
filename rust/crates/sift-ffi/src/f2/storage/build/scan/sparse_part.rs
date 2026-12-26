//! Low-I/O sparse-part point-read fast path (`sift_f2_sparse_part_scan`).

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::scan_algo::{coalesce_prefetch_pages, sparse_pred_eval_order};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;

use crate::f2_derived_compact_ffi::scope::sift_scope_router_part_granules;
use crate::f2_part_l0_ffi::zone_verdict::{SiftZone, ZoneVerdict, sift_f2_zone_verdict};
use crate::f2_storage::col_delta::srv_scan::{
    sift_cdi_map_exceptions, sift_cdi_map_granule, sift_cdi_map_remaps, sift_cdi_scan_begin_part,
};
use crate::f2_storage::col_delta::{
    McxtGuard, check_interrupts, run_pg_out, sift_r3_host_alloc_exact_cx,
};
use crate::f2d_storage_ffi::abi::{
    CColDef, CColPred, CGranuleDesc, CSecDirEntry, CVariantExcSummary, SEC_GRANULES, SEC_TID_INDEX,
    SEC_VARIANT_EXC, SEC_ZONES, SIFT_PART_FLAG_INLINE_STREAM,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2Rel, CSiftPart, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has;
use crate::f2d_storage_ffi::prune_ffi::sift_f2_time_window_leaf;
use crate::flip5_agg_exec::f2_bridge_stream::{
    sift_f2_bridge_granule_excluded, sift_f2_tid_range_excludes,
};
use crate::r3_core_ffi::cachebudget_evict::sift_cache_limit_bytes;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_granule;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::{
    sift_part_section, sift_r3_part_read_section, sift_r3_part_read_section_bytes,
};
use crate::r3_f2_gp_ffi::scan_ffi::exec_gran::scan_sparse_rows_impl;
use crate::r3_f2_gp_ffi::scan_ffi::sparse_gran::scan_run_granule_impl;
use crate::r3_f2_gp_ffi::scan_ffi::types::{
    CPartPreds, CScanOp, CScanPgInfo, CSiftF2GranOffer, CSiftLazyGranule, ExactCxGuard,
    FLG_AF_SEEN_ANY, FLG_BOUND_ACTIVE, FLG_HAS_GRAN_SINK, FLG_HAS_PART_DICT_SINK,
    FLG_HAS_PART_SINK, FLG_HAS_ZONE_SINK, FLG_SURVEY, FLG_TID_RANGE, FLG_TIDS_UNNEEDED,
    GSTAT_AIO_BATCHES, GSTAT_AIO_BLOCKS, GSTAT_PRUNED_DICT, GSTAT_PRUNED_SEARCH, GSTAT_PRUNED_TID,
    GSTAT_PRUNED_ZONE, GSTAT_SURVEY, SIFT_COLS_STR, SIFT_NULL_SPARSE_MAX_DIV,
    SIFT_PF_MAX_GAP_PAGES, SIFT_PF_MIN_PAGES, SIFT_SKIP_ALL_MATCH, SIFT_SKIP_PRUNE,
    STAT_PART_PRUNED, STAT_PARTS_READ, STAT_PREFETCHED, STAT_READ, STAT_SKIP_PROBED, STAT_SPARSE,
    STAT_ZONE_SKIPPED, exc_blocks_pred_op, pg_op, row_mask_for_granule, sift_scan_pg_gran_stat,
    sift_scan_pg_misc_cb, sift_scan_pg_set, sift_scan_pg_stat, skip_probe_one,
};
use crate::r3_f2_gp_ffi::scan_ffi::{cur_mcxt, scan_part_preds_impl, sift_f2_bound_excludes};
use crate::r3_f2_pc_ffi::{pg_alloc_in, pg_mcxt_reset};
use crate::r3_f2as_ffi::scan_fetch_part::sift_f2_pending_granule;

use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::pg::BLCKSZ;

const SPARSE_PART_MAX_GRANULES: usize = 8;
#[allow(unused_imports)]
use crate::f2::consts::INVALID_BLK;
#[allow(unused_imports)]
use crate::f2::consts::SEC_GRANULE_TSTRIDE;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_GVIS_HEAP;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CTidIndexEntry {
    pub tid_min: u64,
    pub tid_max: u64,
    pub blk_bloom: u64,
}

unsafe fn point_zone(
    rel: *mut c_void,
    part: *const CSiftPart,
    zs: *const CSecDirEntry,
    col: c_int,
    g: u32,
    out: &mut SiftZone,
) -> Result<bool, SiftError> {
    if zs.is_null() || col < 0 {
        return Ok(false);
    }
    let hdr = unsafe { &(*part).hdr };
    if (col as u32) >= u32::from(hdr.ncols)
        || unsafe { (*zs).len }
            != (u64::from(hdr.ncols) * u64::from(hdr.ngranules) * size_of::<SiftZone>() as u64)
    {
        return Ok(false);
    }
    let off =
        ((col as u64) * u64::from(hdr.ngranules) + u64::from(g)) * size_of::<SiftZone>() as u64;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_r3_part_read_section_bytes(
            rel,
            part.cast(),
            zs.cast(),
            off,
            size_of::<SiftZone>() as u64,
            (out as *mut SiftZone).cast(),
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
unsafe fn ensure_exc(
    rel: *mut c_void,
    s: *mut c_void,
    cd_map: *const c_void,
    schema: *const CSiftColSchema,
    part: *const CSiftPart,
    exc_loaded: &mut bool,
    exc: &mut *const CVariantExcSummary,
    nexc: &mut c_int,
) -> Result<(), SiftError> {
    if *exc_loaded {
        return Ok(());
    }
    let (raw, len) = {
        let (mut l, mut r, mut eb) = (0u64, ptr::null_mut(), SiftErrBuf::zeroed());
        let st = unsafe {
            sift_r3_part_read_section(rel, part.cast(), SEC_VARIANT_EXC, &mut l, &mut r, &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        (r, l)
    };
    *exc = raw.cast();
    *nexc = if raw.is_null() {
        0
    } else {
        (len as usize / size_of::<CVariantExcSummary>()) as c_int
    };
    *exc = unsafe { sift_cdi_map_exceptions(s, cd_map.cast(), schema, *exc, nexc) };
    *exc_loaded = true;
    Ok(())
}

unsafe fn sparse_prefetch_granules(
    rel: *mut c_void,
    s: *mut c_void,
    info: &CScanPgInfo,
    part: *const CSiftPart,
    gds: &[CGranuleDesc],
    surv: &[usize],
) -> Result<(), SiftError> {
    let gs = unsafe { sift_part_section(part.cast(), SEC_GRANULES) }.cast::<CSecDirEntry>();
    let p = unsafe { &*part };
    if info.flag(FLG_SURVEY)
        || gs.is_null()
        || (p.hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0
        || !p.remote.is_null()
        || !p.wide.is_null()
        || surv.is_empty()
    {
        return Ok(());
    }
    let gs_off = unsafe { (*gs).off };
    let payload = SIFT_PAGE_PAYLOAD as u64;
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
    if np < SIFT_PF_MIN_PAGES {
        return Ok(());
    }
    let mut op = CScanOp {
        rel,
        part,
        p0: pages.as_ptr().cast_mut().cast(),
        n: np as c_int,
        ..Default::default()
    };
    pg_op(53, &mut op)?;
    unsafe {
        sift_scan_pg_stat(STAT_PREFETCHED, np as u64);
        sift_scan_pg_gran_stat(s, GSTAT_AIO_BATCHES, 1);
        sift_scan_pg_gran_stat(s, GSTAT_AIO_BLOCKS, np as u64);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sparse_part_scan_impl(
    rel: *mut c_void,
    s: *mut c_void,
    f: *const CSiftF2Rel,
    schema: *const CSiftColSchema,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    d: *const CSiftPartDesc,
    px: *const c_void,
    snap: *mut c_void,
) -> Result<bool, SiftError> {
    let info = unsafe { CScanPgInfo::load(s) };
    let desc = unsafe { &*d };
    if info.router.is_null()
        || desc.ngranules == 0
        || !info.preloaded.is_null()
        || !info.cands.is_null()
        || info.ndyn_preds > 0
        || (info.npreds == 0 && (info.flag(FLG_HAS_PART_DICT_SINK) || info.flag(FLG_HAS_ZONE_SINK)))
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
    let ng = unsafe {
        sift_scope_router_part_granules(
            info.router.cast(),
            desc.part_gen,
            desc.ngranules,
            gids.as_mut_ptr(),
            SPARSE_PART_MAX_GRANULES as u32,
        )
    };
    if ng as usize > SPARSE_PART_MAX_GRANULES {
        return Ok(false);
    }
    if ng == 0 {
        return Ok(true);
    }
    let mut part_cx = info.part_cx;
    if part_cx.is_null() {
        let mut eb = SiftErrBuf::zeroed();
        let st = unsafe {
            sift_r3_host_alloc_exact_cx(
                info.cx,
                c"sift f2 scan part".as_ptr(),
                &mut part_cx,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        unsafe { sift_scan_pg_set(s, 6, part_cx as usize) };
    }
    struct ResetGuard(*mut c_void);
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            unsafe { pg_mcxt_reset(self.0) };
        }
    }
    unsafe { pg_mcxt_reset(part_cx) };
    let _rg = ResetGuard(part_cx);
    let _mg = unsafe { McxtGuard::switch_to(part_cx) };

    let mut pop = CScanOp {
        rel,
        desc: d,
        e,
        ..Default::default()
    };
    pg_op(47, &mut pop)?;
    let part = pop.p0.cast::<CSiftPart>();
    let zs = unsafe { sift_part_section(part.cast(), SEC_ZONES) }.cast::<CSecDirEntry>();
    let mut need_tix = CScanOp {
        s,
        px,
        ..Default::default()
    };
    unsafe { sift_scan_pg_misc_cb(6, &mut need_tix) };
    let ts = if need_tix.b0 {
        unsafe { sift_part_section(part.cast(), SEC_TID_INDEX) }.cast::<CSecDirEntry>()
    } else {
        ptr::null()
    };
    let patched = !tv.is_null() && unsafe { (*tv).has_col_delta };
    let mut exc_loaded =
        unsafe { sift_part_section(part.cast(), SEC_VARIANT_EXC) }.is_null() && !patched;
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
    let mut pp: CPartPreds = unsafe { zeroed() };

    unsafe {
        sift_scan_pg_set(s, 2, d as usize);
        sift_scan_pg_set(s, 1, 0);
        pp.cd_map =
            sift_cdi_scan_begin_part(s, ptr::null_mut(), rel, schema, e, tv, ver, part, snap)
                .cast();
        sift_scan_pg_stat(STAT_PARTS_READ, 1);
        let mut rpop = CScanOp {
            part,
            ..Default::default()
        };
        sift_scan_pg_misc_cb(8, &mut rpop);
    }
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
        n: ng as c_int,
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
        unsafe {
            ensure_exc(
                rel,
                s,
                pp.cd_map,
                schema,
                part,
                &mut exc_loaded,
                &mut exc,
                &mut nexc,
            )?
        };
        let mut fbop = make_zone_op(exc, nexc);
        fbop.p2 = gids.as_ptr().cast_mut().cast();
        fbop.p3 = gds.as_ptr().cast_mut().cast();
        fbop.n = ng as c_int;
        pg_op(51, &mut fbop)?;
        fbop.p4.cast::<bool>()
    } else {
        ptr::null()
    };

    let ord = sparse_pred_eval_order(info.npreds.max(0) as usize, |k| {
        let col = unsafe { (*info.preds.add(k)).col } as usize;
        unsafe { (*(*schema).cols.add(col)).store == SIFT_COLS_STR }
    });

    for i in 0..ng as usize {
        check_interrupts()?;
        let g = gids[i];
        let mask = unsafe { row_mask_for_granule(&info, s, g) };
        if !mask.is_null() {
            let mut eop = CScanOp {
                p0: mask.cast_mut().cast(),
                n: c_int::from(gds[i].nrows),
                b0: true,
                ..Default::default()
            };
            unsafe { sift_scan_pg_misc_cb(11, &mut eop) };
            if eop.b1 {
                unsafe { sift_scan_pg_gran_stat(s, GSTAT_PRUNED_TID, 1) };
                continue;
            }
        }
        if info.flag(FLG_BOUND_ACTIVE) {
            let bcol = unsafe { *info.sink_leaves.add(info.bound_sink_leaf as usize) };
            let mut bz = SiftZone {
                min_bits: 0,
                max_bits: 0,
                nnull: 0,
                flags: 0,
            };
            if unsafe { point_zone(rel, part, zs, bcol, g, &mut bz)? } {
                unsafe {
                    ensure_exc(
                        rel,
                        s,
                        pp.cd_map,
                        schema,
                        part,
                        &mut exc_loaded,
                        &mut exc,
                        &mut nexc,
                    )?
                };
                let bexc = unsafe { sift_f2_exc_has(exc, nexc, g, bcol) };
                if unsafe { sift_f2_bound_excludes(info.bound, &bz, bexc) } {
                    unsafe {
                        sift_scan_pg_stat(STAT_ZONE_SKIPPED, 1);
                        sift_scan_pg_gran_stat(s, GSTAT_PRUNED_ZONE, 1);
                    }
                    continue;
                }
            }
        }
        if info.nzones > 0 {
            let zex = if !zone_excl.is_null() {
                unsafe { *zone_excl.add(i) }
            } else {
                unsafe {
                    ensure_exc(
                        rel,
                        s,
                        pp.cd_map,
                        schema,
                        part,
                        &mut exc_loaded,
                        &mut exc,
                        &mut nexc,
                    )?
                };
                let mut exop = make_zone_op(exc, nexc);
                exop.g = g;
                exop.n = c_int::from(gds[i].nrows);
                exop.p2 = exc.cast_mut().cast();
                pg_op(52, &mut exop)?;
                exop.b0
            };
            if zex {
                unsafe {
                    sift_scan_pg_stat(STAT_ZONE_SKIPPED, 1);
                    sift_scan_pg_gran_stat(s, GSTAT_PRUNED_ZONE, 1);
                }
                continue;
            }
        }
        let mut skip = false;
        for &k in &ord {
            if skip {
                break;
            }
            let p = unsafe { &*info.preds.add(k) };
            let col = p.col;
            if !has_pred_z[i * np + k] {
                has_pred_z[i * np + k] =
                    unsafe { point_zone(rel, part, zs, col, g, &mut pred_z[i * np + k])? };
            }
            if !has_pred_z[i * np + k] {
                continue;
            }
            let col_def = unsafe { &*(*schema).cols.add(col as usize) };
            let pset = unsafe {
                info.psets
                    .cast::<crate::f2e_f2agg_ffi::pred::CSiftPredSet>()
                    .add(k)
            };
            let zv = unsafe {
                sift_f2_zone_verdict(
                    (col_def as *const CColDef).cast(),
                    (p as *const CColPred).cast(),
                    &pred_z[i * np + k],
                    u32::from(gds[i].nrows),
                    false,
                    pset.cast(),
                )
            };
            if zv == ZoneVerdict::ZNone || zv == ZoneVerdict::ZAll {
                unsafe {
                    ensure_exc(
                        rel,
                        s,
                        pp.cd_map,
                        schema,
                        part,
                        &mut exc_loaded,
                        &mut exc,
                        &mut nexc,
                    )?
                };
                let he = if patched {
                    unsafe { sift_f2_exc_has(exc, nexc, g, col) }
                } else {
                    unsafe {
                        exc_blocks_pred_op(rel, ptr::null_mut(), part, schema, p, exc, nexc, g)?
                    }
                };
                exceptions[i * np + k] = he;
                if !he {
                    skip = zv == ZoneVerdict::ZNone;
                    decided[i * np + k] = zv == ZoneVerdict::ZAll;
                }
            }
        }
        if skip {
            unsafe {
                sift_scan_pg_stat(STAT_ZONE_SKIPPED, 1);
                sift_scan_pg_gran_stat(s, GSTAT_PRUNED_ZONE, 1);
            }
            continue;
        }
        if !ts.is_null()
            && unsafe { (*ts).len }
                == u64::from(unsafe { (*part).hdr.ngranules }) * size_of::<CTidIndexEntry>() as u64
        {
            let mut teb = SiftErrBuf::zeroed();
            let tst = unsafe {
                sift_r3_part_read_section_bytes(
                    rel,
                    part.cast(),
                    ts.cast(),
                    u64::from(g) * size_of::<CTidIndexEntry>() as u64,
                    size_of::<CTidIndexEntry>() as u64,
                    (&raw mut tix[i]).cast(),
                    &mut teb,
                )
            };
            if tst != SiftStatus::Ok {
                return Err(err_from_buf(tst, &teb));
            }
            has_tix[i] = true;
            let remaps = unsafe { sift_cdi_map_remaps(pp.cd_map.cast(), g) };
            if unsafe {
                sift_f2_bridge_granule_excluded(
                    info.bridge,
                    remaps,
                    tix[i].tid_min,
                    tix[i].tid_max,
                    tix[i].blk_bloom,
                )
            } {
                unsafe { sift_scan_pg_gran_stat(s, GSTAT_PRUNED_SEARCH, 1) };
                if !info.bridge_skipped.is_null() {
                    unsafe { *info.bridge_skipped += 1 };
                }
                continue;
            }
            if !info.bridge_seen.is_null() {
                unsafe { *info.bridge_seen += 1 };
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
                unsafe { sift_scan_pg_gran_stat(s, GSTAT_PRUNED_TID, 1) };
                continue;
            }
        } else if !info.bridge_seen.is_null() {
            unsafe { *info.bridge_seen += 1 };
        }
        if surv.len() < SPARSE_PART_MAX_GRANULES {
            surv.push(i);
        }
    }
    if surv.is_empty() {
        return Ok(true);
    }
    unsafe {
        ensure_exc(
            rel,
            s,
            pp.cd_map,
            schema,
            part,
            &mut exc_loaded,
            &mut exc,
            &mut nexc,
        )?
    };
    if nexc > 0 {
        for &i in &surv {
            let g = gids[i];
            for k in 0..info.npreds.max(0) as usize {
                let p = unsafe { &*info.preds.add(k) };
                let he = if patched {
                    unsafe { sift_f2_exc_has(exc, nexc, g, p.col) }
                } else {
                    unsafe {
                        exc_blocks_pred_op(rel, ptr::null_mut(), part, schema, p, exc, nexc, g)?
                    }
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
    if !unsafe { scan_part_preds_impl(rel, s, schema, part, exc, nexc, &raw mut pp)? } {
        unsafe {
            sift_scan_pg_stat(STAT_PART_PRUNED, 1);
            sift_scan_pg_gran_stat(s, GSTAT_PRUNED_DICT, surv.len() as u64);
        }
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
    let info2 = unsafe { CScanPgInfo::load(s) };
    unsafe { sift_scan_pg_set(s, 1, usize::from(info2.flag(FLG_TIDS_UNNEEDED) && !patched)) };

    let mut stride_pred: c_int = -1;
    if info.npreds > 0 && !unsafe { sift_part_section(part.cast(), SEC_GRANULE_TSTRIDE) }.is_null()
    {
        let stride_leaf = unsafe { (*f).spec.time_cols[0] } - 1;
        let mut use_st = false;
        let mut slo = 0i64;
        let mut shi = 0i64;
        if stride_leaf >= 0
            && unsafe {
                sift_f2_time_window_leaf(
                    stride_leaf,
                    info.preds.cast(),
                    info.npreds,
                    &mut use_st,
                    &mut slo,
                    &mut shi,
                )
            }
            && use_st
        {
            pp.stride_leaf = stride_leaf;
            pp.stride_lo = slo;
            pp.stride_hi = shi;
            for k in 0..info.npreds as usize {
                if unsafe { (*info.preds.add(k)).col } == stride_leaf {
                    stride_pred = k as c_int;
                }
            }
        }
    }
    if !pp.skip.is_null() {
        let mut kept = Vec::with_capacity(surv.len());
        for &i in &surv {
            let g = gids[i];
            let mut ok = true;
            for k in 0..info.npreds.max(0) as usize {
                let sqk = unsafe { *pp.sq.add(k) };
                if !sqk.is_null() && !decided[i * np + k] && !exceptions[i * np + k] {
                    unsafe { sift_scan_pg_stat(STAT_SKIP_PROBED, 1) };
                    let sv = unsafe {
                        skip_probe_one(
                            rel,
                            s,
                            part,
                            pp.skip,
                            sqk,
                            g,
                            has_pred_z[i * np + k] && pred_z[i * np + k].nnull == 0,
                        )?
                    };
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
        unsafe { sift_scan_pg_gran_stat(s, GSTAT_SURVEY, surv.len() as u64) };
        return Ok(true);
    }
    unsafe { sparse_prefetch_granules(rel, s, &info, part, &gds, &surv)? };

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
        let mask = unsafe { row_mask_for_granule(&info, s, g) };
        let tix_ptr = if has_tix[i] {
            (&tix[i] as *const CTidIndexEntry).cast()
        } else {
            ptr::null()
        };
        let pend_hit = unsafe { sift_f2_pending_granule(pp.cd_map, g, px, tix_ptr) };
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
            unsafe { sift_dv_granule(dv.cast(), g) }.cast()
        };
        if mask.is_null() && info.flag(FLG_HAS_GRAN_SINK) && info.bridge.is_null() {
            for k in 0..info.npreds.max(0) as usize {
                if !has_pred_z[i * np + k] {
                    let col = unsafe { (*info.preds.add(k)).col };
                    has_pred_z[i * np + k] =
                        unsafe { point_zone(rel, part, zs, col, g, &mut pred_z[i * np + k])? };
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
                desc: d,
                schema,
                g,
                _pad0: 0,
                gd: &gds[i],
                dead: dg,
                snap,
                preds: info.preds,
                psets: info.psets,
                npreds: info.npreds,
                _pad1: 0,
                decided: decided[i * np..].as_ptr(),
                zones: oz.as_ptr(),
                exceptions: oe.as_ptr(),
                pend_hit,
                _pad2: [0; 7],
                patch: unsafe { sift_cdi_map_granule(pp.cd_map.cast(), g) }.cast(),
                patch_attno: ptr::null(),
                px,
                vis: SIFT_GVIS_HEAP,
                _pad3: 0,
                phys: ptr::null(),
                _pad4: 0,
            };
            let mut gso = CScanOp {
                s,
                p0: (&offer as *const CSiftF2GranOffer).cast_mut().cast(),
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
            let _mg = unsafe { McxtGuard::switch_to(gcx) };
            let mut mop = CScanOp {
                cx: gcx,
                ..Default::default()
            };
            pg_op(17, &mut mop)?;
            let gdec = pg_alloc_in(gcx, np, false)?.cast::<bool>();
            unsafe { ptr::copy_nonoverlapping(decided[i * np..].as_ptr(), gdec, np) };
            unsafe { sift_scan_pg_stat(STAT_READ, 1) };
            let ncand = unsafe {
                scan_sparse_rows_impl(
                    rel,
                    s,
                    schema,
                    part,
                    &gds[i],
                    exceptions[i * np..].as_ptr(),
                    gdec,
                    cand.as_mut_ptr(),
                )?
            };
            if ncand >= 0 {
                unsafe { sift_scan_pg_stat(STAT_SPARSE, 1) };
            }
            let mut lg: CSiftLazyGranule = unsafe { zeroed() };
            let mut lop = CScanOp {
                rel,
                part,
                g,
                p0: (&gds[i] as *const CGranuleDesc).cast_mut().cast(),
                lg: &raw mut lg,
                ..Default::default()
            };
            pg_op(10, &mut lop)?;
            unsafe {
                scan_run_granule_impl(
                    rel,
                    s,
                    schema,
                    part,
                    &pp,
                    dg,
                    px,
                    snap,
                    gcx,
                    g,
                    &raw mut lg,
                    gdec,
                    exceptions[i * np..].as_ptr(),
                    mask,
                    ncand,
                    cand.as_ptr(),
                    pend_hit,
                    szp,
                    gold,
                )?;
            }
        }
        unsafe { pg_mcxt_reset(gcx) };
    }
    Ok(true)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_sparse_part_scan`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_sparse_part_scan(
    rel: *mut c_void,
    s: *mut c_void,
    f: *const CSiftF2Rel,
    schema: *const CSiftColSchema,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    d: *const CSiftPartDesc,
    px: *const c_void,
    snap: *mut c_void,
) -> bool {
    run_pg_out(rel, false, || {
        // SAFETY: caller upholds valid pointers.
        unsafe { sparse_part_scan_impl(rel, s, f, schema, e, tv, ver, d, px, snap) }
    })
}
