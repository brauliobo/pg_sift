//! Thin C-ABI FFI shims draining stage-flush batch coalescing, live-gen checks,
//! fallback splitting, serializable block dedup, and directory chain read
//! orchestration from `src/table/f2/col_delta/{maint_pg,maint_pg_ext,dir_pg}.c`
//! into `#![forbid(unsafe_code)]` `sift_table_f2::col_delta::chain_ops`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::SiftError;
use sift_table_f2::col_delta::chain_ops;

use crate::f2_fsm_manifest_ffi::col_delta_batch_ffi::{
    CSiftColDeltaBatch as FmBatch, CSiftColDeltaRun, sift_col_delta_run_feed,
    sift_col_delta_run_init,
};
use crate::f2_fsm_manifest_ffi::col_delta_types::CSiftColDeltaStage;
use crate::ffi_guard;
use crate::r3_tbl2_ffi::cd_compact::CSiftColDeltaChain;
use crate::r3_tbl2_ffi::cd_dir_cov::{
    CSiftCdCoverage, CSiftColDeltaDirEntry as R3DirEntry, CSiftColDeltaPageReader,
    CSiftColDeltaPrune, sift_rs_cddir_read_entries, sift_rs_cddir_read_entries_cov,
};
use crate::r3_tbl2_ffi::cd_dir_io::sift_rs_cddir_read_dir_chain;
use crate::r3_tbl2_ffi::cd_xlog::CSiftColDeltaAnchor as R3Anchor;
use crate::table_core::host_helpers::{host_alloc, host_free};

use crate::guard::opt_slice;
use crate::r3_f2_fm_ffi::col_delta_core::chain::sift_rs_col_delta_batch_add;
use crate::r3_f2_fm_ffi::col_delta_core::stage::sift_rs_col_delta_stage_by_part;
use crate::r3_f2_fm_ffi::col_delta_core::stage::sift_rs_col_delta_stage_release;
use crate::table_core::common::host_call;
use crate::table_core::common::host_err;

const SIFT_COL_DELTA_RUN_OUT_BYTES: usize = 8192;

#[inline]
unsafe fn read_hdr(rec: *const u8) -> SiftColDeltaEntryHdr {
    // SAFETY: caller guarantees `rec` has at least 32 readable bytes.
    unsafe { ptr::read_unaligned(rec.cast::<SiftColDeltaEntryHdr>()) }
}

/// Runs `sift_rs_col_delta_stage_by_part` and (when `serializable`) extracts,
/// sorts, and deduplicates `tid_blk` into a `palloc` `BlockNumber[]` (`maint_pg.c`).
///
/// # Safety
/// All pointers must be valid per caller contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdf_stage_by_part_blocks(
    cd: *mut CSiftColDeltaStage,
    pressure: bool,
    serializable: bool,
    ord_out: *mut *mut c_int,
    nlive_out: *mut c_int,
    pages_out: *mut *mut u32,
    npages_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut ord: *mut c_int = ptr::null_mut();
        let mut nlive: c_int = 0;
        // SAFETY: delegates directly to `r3_f2_fm_ffi::col_delta_core::stage`.
        host_call(|eb| unsafe {
            sift_rs_col_delta_stage_by_part(cd, pressure, &mut nlive, &mut ord, eb)
        })?;
        let mut pgs: *mut u32 = ptr::null_mut();
        let mut npages: c_int = 0;
        if nlive > 0 && serializable && !ord.is_null() {
            let n = nlive as usize;
            // SAFETY: `cd->items` and `ord[0..n]` are valid per `stage_by_part`.
            let mut blks: Vec<u32> = unsafe {
                let stage = &*cd;
                let ord_slice = opt_slice(ord, n);
                let mut v = Vec::with_capacity(n);
                for &idx in ord_slice {
                    let rec = (*stage.items.add(idx as usize)).rec;
                    v.push(read_hdr(rec).tid_blk);
                }
                v
            };
            let uniq = chain_ops::sort_dedup_u32(&mut blks);
            // SAFETY: allocates `BlockNumber[]` in `CurrentMemoryContext` for C caller.
            unsafe {
                let buf = host_alloc(ptr::null_mut(), uniq.max(1) * size_of::<u32>(), 4, false)
                    .cast::<u32>();
                if buf.is_null() {
                    return Err(SiftError::Oom {
                        msg: "out of memory allocating serializable conflict blocks".to_owned(),
                        hint: String::new(),
                    });
                }
                if uniq > 0 {
                    ptr::copy_nonoverlapping(blks.as_ptr(), buf, uniq);
                }
                pgs = buf;
                npages = uniq as c_int;
            }
        }
        // SAFETY: output pointers are writable.
        unsafe {
            *ord_out = ord;
            *nlive_out = nlive;
            *pages_out = pgs;
            *npages_out = npages;
        }
        Ok(())
    })
}

/// Checks whether every live record in `ord[lo..hi]` still matches `manifest_gen`.
///
/// # Safety
/// `cd` and `ord` must be valid for `lo..hi`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdf_run_fast_check(
    cd: *const CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
    manifest_gen: u64,
) -> bool {
    if cd.is_null() || ord.is_null() || manifest_gen == 0 {
        return false;
    }
    // SAFETY: `cd->items` and `ord[lo..hi]` are valid.
    unsafe {
        let stage = &*cd;
        for k in lo.max(0)..hi.max(lo) {
            let idx = *ord.add(k as usize) as usize;
            let it = &*stage.items.add(idx);
            if !it.rec.is_null() && it.manifest_gen != manifest_gen {
                return false;
            }
        }
    }
    true
}

/// Checks whether every live record in `ord[lo..hi]` has its `part_gen` inside `live_gens[0..nlive]`.
///
/// # Safety
/// `cd`, `ord`, and `live_gens` must be valid for their bounds.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdf_run_gens_in(
    cd: *const CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
    live_gens: *const u64,
    nlive: c_int,
) -> bool {
    if cd.is_null() || ord.is_null() {
        return true;
    }
    // SAFETY: `live_gens` has `nlive` readable items; `cd->items` and `ord[lo..hi]` are valid.
    let (live, rec_gens) = unsafe {
        let stage = &*cd;
        let mut rg = Vec::with_capacity((hi - lo).max(0) as usize);
        for k in lo.max(0)..hi.max(lo) {
            let idx = *ord.add(k as usize) as usize;
            let rec = (*stage.items.add(idx)).rec;
            if !rec.is_null() {
                rg.push(read_hdr(rec).part_gen);
            }
        }
        (opt_slice(live_gens, nlive.max(0) as usize), rg)
    };
    chain_ops::partition_gens_cover_all(live, &rec_gens)
}

/// Coalesces live records in `ord[lo..hi]` through `SiftColDeltaRun` into `batch`.
///
/// # Safety
/// `cd`, `ord`, `batch`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdf_build_batch(
    cd: *const CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
    next_fxid: u64,
    batch: *mut FmBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut out = [0u8; SIFT_COL_DELTA_RUN_OUT_BYTES];
        // SAFETY: initializes `SiftColDeltaRun` and iterates `ord[lo..=hi]`.
        unsafe {
            let mut run: CSiftColDeltaRun = core::mem::MaybeUninit::zeroed().assume_init();
            sift_col_delta_run_init(&mut run);
            let stage = &*cd;
            for k in lo.max(0)..=hi.max(lo) {
                let rec = if k < hi {
                    let idx = *ord.add(k as usize) as usize;
                    let r = (*stage.items.add(idx)).rec;
                    if r.is_null() {
                        continue;
                    }
                    r
                } else {
                    ptr::null()
                };
                let n = sift_col_delta_run_feed(&mut run, rec, out.as_mut_ptr()) as usize;
                let mut at = 0usize;
                while at < n {
                    let h = read_hdr(out.as_ptr().add(at));
                    host_call(|eb| {
                        sift_rs_col_delta_batch_add(batch, next_fxid, out.as_ptr().add(at), eb)
                    })?;
                    at += usize::from(h.rec_bytes);
                }
            }
        }
        Ok(())
    })
}

/// Releases all live staged items in `ord[lo..hi]`.
///
/// # Safety
/// `cd`, `ord`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdf_release_run(
    cd: *mut CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `cd` and `ord[lo..hi]` are valid.
        unsafe {
            let stage = &*cd;
            for k in lo.max(0)..hi.max(lo) {
                let idx = *ord.add(k as usize);
                if !(*stage.items.add(idx as usize)).rec.is_null() {
                    host_call(|eb| sift_rs_col_delta_stage_release(cd, idx, eb))?;
                }
            }
        }
        Ok(())
    })
}

/// Computes the fallback split index for `rem` trailing live records in `ord[lo..hi]`,
/// releases `ord[lo..sp]`, and writes `*sp_out = sp`.
///
/// # Safety
/// `cd`, `ord`, `sp_out`, and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdf_split_fallback(
    cd: *mut CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
    rem: u32,
    sp_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `cd` and `ord[lo..hi]` are valid.
        let sp = unsafe {
            let stage = &*cd;
            chain_ops::fallback_split_point(lo.max(0) as usize, hi.max(lo) as usize, rem, |k| {
                let idx = *ord.add(k) as usize;
                !(*stage.items.add(idx)).rec.is_null()
            }) as c_int
        };
        // SAFETY: releases `ord[lo..sp]`.
        host_call(|eb| unsafe { sift_rs_cdf_release_run(cd, ord, lo, sp, eb) })?;
        // SAFETY: `sp_out` is writable.
        unsafe { *sp_out = sp };
        Ok(())
    })
}

/// Reads an indexed CDDIR chain in full (`sift_cddir_chain_read` in `dir_pg.c`).
///
/// # Safety
/// All non-null pointers must be valid per C caller contract.
pub unsafe extern "C" fn sift_rs_cddir_chain_read_full(
    anchor: *const R3Anchor,
    reader: *const CSiftColDeltaPageReader,
    prune: *const CSiftColDeltaPrune,
    out: *mut CSiftColDeltaChain,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut ents: *mut R3DirEntry = ptr::null_mut();
        let mut cov: *mut CSiftCdCoverage = ptr::null_mut();
        let mut ncov: u32 = 0;
        let mut comp = false;
        let mut why: *const c_char = ptr::null();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: delegates directly to `r3_tbl2_ffi::cd_dir_io` and `cd_dir_cov`.
        unsafe {
            *why_out = ptr::null();
            host_call(|eb| {
                sift_rs_cddir_read_dir_chain(
                    anchor,
                    reader,
                    0,
                    &mut (*out).dir_blks,
                    &mut (*out).ndir,
                    true,
                    &mut ents,
                    &mut cov,
                    &mut ncov,
                    &mut comp,
                    &mut why,
                    eb,
                )
            })?;
            if !why.is_null() {
                *why_out = why;
                return Ok(());
            }
            let npages = (*anchor).npages as c_int;
            let st2 = if comp {
                sift_rs_cddir_read_entries_cov(
                    ents, npages, cov, ncov, reader, prune, out, &mut why, &mut eb,
                )
            } else {
                sift_rs_cddir_read_entries(ents, npages, reader, prune, out, &mut why, &mut eb)
            };
            if !cov.is_null() {
                host_free(cov.cast());
            }
            if !ents.is_null() {
                host_free(ents.cast());
            }
            if st2 != SiftStatus::Ok {
                return Err(host_err(st2, &eb));
            }
            *why_out = why;
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
unsafe fn collect_page_checked(
    col: *mut crate::r3_f2_fm_ffi::col_delta_overlay::CSiftColDeltaCollector,
    pg: *const u8,
    from: u32,
    to: u32,
    part_gen: u64,
    ngranules: u32,
    granule: u32,
    ops: *const c_void,
    eb: &mut SiftErrBuf,
) -> Result<bool, SiftError> {
    let mut why: *const c_char = ptr::null();
    let mut ok = false;
    // SAFETY: caller guarantees valid collector, page, and ops pointers.
    let st = unsafe {
        crate::r3_f2_fm_ffi::col_delta_overlay::sift_rs_col_delta_collect_page(
            col, pg, from, to, part_gen, ngranules, granule, ops, &mut why, &mut ok, eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(host_err(st, eb));
    }
    Ok(ok)
}

/// Runs `mc_collect` for one page inside `sift_r3_mc_build_slot_try` (`maint_pg_ext.c`).
///
/// # Safety
/// All non-null pointers must be valid per C caller contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mc_collect_page(
    blk: u32,
    pg: *const c_char,
    mut from: u32,
    spg: u64,
    rpg: u64,
    rng: u32,
    g: u32,
    sg: u32,
    sk_fn: *const c_void,
    sk_ctx: *mut c_void,
    c: *mut crate::r3_f2_fm_ffi::col_delta_overlay::CSiftColDeltaCollector,
    tail: *mut crate::r3_f2_fm_ffi::col_delta_overlay::CSiftColDeltaCollector,
    ops: *const c_void,
    tail_ops: *const c_void,
    for_gen_fn: *const c_void,
    for_gen_ctx: *mut c_void,
    cut_pg_io: *mut *mut c_char,
    cut_blk_io: *mut u32,
    cut_used_io: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::r3_f2_fm_ffi::col_delta_overlay::{
        sift_rs_col_delta_collect_page_by_gen, sift_rs_col_delta_page_cut,
    };
    use sift_abi::SIFT_RS_BLCKSZ;

    ffi_guard!(err, {
        // SAFETY: `pg` is an 8192-byte page; `cut_*_io` and `ok_out` are writable.
        unsafe {
            let page_bytes = opt_slice(pg.cast::<u8>(), SIFT_RS_BLCKSZ);
            let used = sift_table_f2::col_delta::watch_page_used(page_bytes);
            let mut eb = SiftErrBuf::zeroed();
            if (*cut_pg_io).is_null() {
                let mut cut = used;
                host_call(|eb| {
                    sift_rs_col_delta_page_cut(
                        pg.cast::<u8>(),
                        from,
                        spg,
                        sk_fn,
                        sk_ctx,
                        &mut cut,
                        eb,
                    )
                })?;
                if spg == 0 {
                    host_call(|eb| {
                        sift_rs_col_delta_collect_page_by_gen(
                            pg.cast::<u8>(),
                            from,
                            cut,
                            ops,
                            for_gen_fn,
                            for_gen_ctx,
                            eb,
                        )
                    })?;
                } else if !collect_page_checked(
                    c,
                    pg.cast::<u8>(),
                    from,
                    cut,
                    spg,
                    rng,
                    sg,
                    ops,
                    &mut eb,
                )? {
                    *ok_out = false;
                    return Ok(());
                }
                if cut == used {
                    *ok_out = true;
                    return Ok(());
                }
                let copy = host_alloc(ptr::null_mut(), SIFT_RS_BLCKSZ, 8, false).cast::<c_char>();
                if copy.is_null() {
                    return Err(SiftError::Oom {
                        msg: "out of memory copying mapcache cut page".to_owned(),
                        hint: String::new(),
                    });
                }
                ptr::copy_nonoverlapping(pg, copy, SIFT_RS_BLCKSZ);
                *cut_pg_io = copy;
                *cut_blk_io = blk;
                *cut_used_io = cut;
                from = cut;
            }
            *ok_out = collect_page_checked(
                tail,
                pg.cast::<u8>(),
                from,
                used,
                rpg,
                rng,
                g,
                tail_ops,
                &mut eb,
            )?;
        }
        Ok(())
    })
}
