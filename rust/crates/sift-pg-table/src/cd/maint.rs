use crate::cd::compact::CSiftColDeltaChain;
use crate::cd::dir_cov_pg::{
    CSiftColDeltaPageReader, CSiftColDeltaPrune, SiftRsCddirReadEntriesCovArgs,
    sift_rs_cddir_read_entries, sift_rs_cddir_read_entries_cov,
};
use crate::cd::dir_io::{SiftRsCddirReadDirChainArgs, sift_rs_cddir_read_dir_chain};
use crate::cd::xlog::CSiftColDeltaAnchor as Anchor;
use crate::common::SIFT_COL_DELTA_RUN_OUT_BYTES;
use crate::common::{host_call, host_err};
use crate::host::sift_rs_col_delta_batch_add;
use crate::host::{sift_col_delta_run_feed, sift_col_delta_run_init};
use crate::host::{sift_rs_col_delta_stage_by_part, sift_rs_col_delta_stage_release};
use crate::host_helpers::{host_alloc, host_free};
use crate::types::CSiftColDeltaStage;
use crate::types::{CSiftColDeltaBatch as FmBatch, CSiftColDeltaRun};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_table_f2::col_delta::chain;
#[inline]
unsafe fn read_hdr(rec: *const u8) -> SiftColDeltaEntryHdr {
    unsafe { ptr::read_unaligned(rec.cast::<SiftColDeltaEntryHdr>()) }
}
pub unsafe fn sift_rs_cdf_stage_by_part_blocks(
    cd: *mut CSiftColDeltaStage,
    pressure: bool,
    serializable: bool,
    ord_out: &mut *mut c_int,
    nlive_out: &mut c_int,
    pages_out: &mut *mut u32,
    npages_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let mut ord = ptr::null_mut();
        let mut nlive: c_int = 0;
        host_call(|eb| {
            crate::guard::run_ffi(eb, || {
                sift_rs_col_delta_stage_by_part(cd, pressure, &mut nlive, &mut ord)
            })
        })?;
        let mut pgs: *mut u32 = ptr::null_mut();
        let mut npages: c_int = 0;
        if nlive > 0 && serializable && !ord.is_null() {
            let n = nlive as usize;
            let mut blks: Vec<u32> = {
                let stage = &*cd;
                let ord_slice = opt_slice(ord, n);
                let mut v = Vec::with_capacity(n);
                for &idx in ord_slice {
                    let rec = (*stage.items.add(idx as usize)).rec;
                    v.push(read_hdr(rec).tid_blk);
                }
                v
            };
            let uniq = chain::sort_dedup_u32(&mut blks);
            {
                let buf = host_alloc(ptr::null_mut(), uniq.max(1) * size_of::<u32>(), 4, false)
                    .cast::<u32>();
                if buf.is_null() {
                    return Err(SiftError::oom(
                        "out of memory allocating serializable conflict blocks",
                        String::new(),
                    ));
                }
                if uniq > 0 {
                    ptr::copy_nonoverlapping(blks.as_ptr(), buf, uniq);
                }
                pgs = buf;
                npages = uniq as i32;
            }
        }
        *ord_out = ord;
        *nlive_out = nlive;
        *pages_out = pgs;
        *npages_out = npages;
        Ok(())
    }
}
pub unsafe fn sift_rs_cdf_run_fast_check(
    cd: *const CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
    manifest_gen: u64,
) -> bool {
    if cd.is_null() || ord.is_null() || manifest_gen == 0 {
        return false;
    }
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
pub unsafe fn sift_rs_cdf_run_gens_in(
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
    chain::partition_gens_cover_all(live, &rec_gens)
}
pub unsafe fn sift_rs_cdf_build_batch(
    cd: *const CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
    next_fxid: u64,
    batch: *mut FmBatch,
) -> Result<(), SiftError> {
    let mut out = [0u8; SIFT_COL_DELTA_RUN_OUT_BYTES];
    unsafe {
        let mut run: CSiftColDeltaRun = FromZeros::new_zeroed();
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
                    crate::guard::run_ffi(eb, || {
                        sift_rs_col_delta_batch_add(batch, next_fxid, out.as_ptr().add(at))
                    })
                })?;
                at += usize::from(h.rec_bytes);
            }
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_cdf_release_run(
    cd: *mut CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let stage = &*cd;
        for k in lo.max(0)..hi.max(lo) {
            let idx = *ord.add(k as usize);
            if !(*stage.items.add(idx as usize)).rec.is_null() {
                host_call(|eb| {
                    crate::guard::run_ffi(eb, || sift_rs_col_delta_stage_release(cd, idx))
                })?;
            }
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_cdf_split_fallback(
    cd: *mut CSiftColDeltaStage,
    ord: *const c_int,
    lo: c_int,
    hi: c_int,
    rem: u32,
    sp_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let sp = {
            let stage = &*cd;
            chain::fallback_split_point(lo.max(0) as usize, hi.max(lo) as usize, rem, |k| {
                let idx = *ord.add(k) as usize;
                !(*stage.items.add(idx)).rec.is_null()
            }) as i32
        };
        host_call(|eb| crate::guard::run_ffi(eb, || sift_rs_cdf_release_run(cd, ord, lo, sp)))?;
        *sp_out = sp;
        Ok(())
    }
}
pub unsafe fn sift_rs_cddir_chain_read_full(
    anchor: *const Anchor,
    reader: *const CSiftColDeltaPageReader,
    prune: *const CSiftColDeltaPrune,
    out: *mut CSiftColDeltaChain,
    why_out: *mut *const c_char,
) -> Result<(), SiftError> {
    let (mut ents, mut cov) = (ptr::null_mut(), ptr::null_mut());
    let mut ncov = 0u32;
    let (mut comp, mut why) = (false, ptr::null());
    let mut eb = SiftErrBuf::default();
    unsafe {
        *why_out = ptr::null();
        host_call(|eb| {
            crate::guard::run_ffi(eb, || {
                sift_rs_cddir_read_dir_chain(
                    anchor,
                    reader,
                    0,
                    &mut (*out).dir_blks,
                    &mut (*out).ndir,
                    true,
                    SiftRsCddirReadDirChainArgs {
                        entries_out: &mut ents,
                        cov_out: &mut cov,
                        ncov_out: &mut ncov,
                        cov_complete_out: &mut comp,
                        why_out: &mut why,
                    },
                )
            })
        })?;
        if !why.is_null() {
            *why_out = why;
            return Ok(());
        }
        let npages = i32::from((*anchor).npages);
        let st2 = if comp {
            sift_rs_cddir_read_entries_cov(SiftRsCddirReadEntriesCovArgs {
                ent: ents,
                n: npages,
                cov,
                ncov,
                reader,
                prune,
                out,
                why_out: &mut why,
                err: &mut eb,
            })
        } else {
            sift_rs_cddir_read_entries(ents, npages, reader, prune, out, &mut why, &mut eb)
        };
        if !cov.is_null() {
            host_free(cov);
        }
        if !ents.is_null() {
            host_free(ents);
        }
        if st2 != SiftStatus::Ok {
            return Err(host_err(st2, &eb));
        }
        *why_out = why;
    }
    Ok(())
}
struct CollectPageCheckedArgs<'a0, 'a1> {
    col: &'a0 mut crate::types::CSiftColDeltaCollector,
    pg: *const u8,
    from: u32,
    to: u32,
    part_gen: u64,
    ngranules: u32,
    granule: u32,
    ops: *const c_void,
    eb: &'a1 mut SiftErrBuf,
}
unsafe fn collect_page_checked(
    CollectPageCheckedArgs {
        col,
        pg,
        from,
        to,
        part_gen,
        ngranules,
        granule,
        ops,
        eb,
    }: CollectPageCheckedArgs<'_, '_>,
) -> Result<bool, SiftError> {
    let (mut why, mut ok) = (ptr::null(), false);
    let st = unsafe {
        crate::guard::run_ffi(eb, || {
            crate::host::sift_rs_col_delta_collect_page(
                col, pg, from, to, part_gen, ngranules, granule, ops, &mut why, &mut ok,
            )
        })
    };
    if st != SiftStatus::Ok {
        return Err(host_err(st, eb));
    }
    Ok(ok)
}
#[derive(Debug)]
pub struct SiftRsMcCollectPageArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub blk: u32,
    pub pg: *const c_char,
    pub from: u32,
    pub spg: u64,
    pub rpg: u64,
    pub rng: u32,
    pub g: u32,
    pub sg: u32,
    pub sk_fn: *const c_void,
    pub sk_ctx: *mut c_void,
    pub c: *mut crate::types::CSiftColDeltaCollector,
    pub tail: *mut crate::types::CSiftColDeltaCollector,
    pub ops: *const c_void,
    pub tail_ops: *const c_void,
    pub for_gen_fn: *const c_void,
    pub for_gen_ctx: *mut c_void,
    pub cut_pg_io: &'a0 mut *mut c_char,
    pub cut_blk_io: &'a1 mut u32,
    pub cut_used_io: &'a2 mut u32,
    pub ok_out: &'a3 mut bool,
    pub err: &'a4 mut SiftErrBuf,
}
pub unsafe fn sift_rs_mc_collect_page(
    SiftRsMcCollectPageArgs {
        blk,
        pg,
        mut from,
        spg,
        rpg,
        rng,
        g,
        sg,
        sk_fn,
        sk_ctx,
        c,
        tail,
        ops,
        tail_ops,
        for_gen_fn,
        for_gen_ctx,
        cut_pg_io,
        cut_blk_io,
        cut_used_io,
        ok_out,
        err,
    }: SiftRsMcCollectPageArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        use crate::host::{sift_rs_col_delta_collect_page_by_gen, sift_rs_col_delta_page_cut};
        use sift_abi::SIFT_RS_BLCKSZ;
        {
            let _f = || {
                {
                    let page_bytes = opt_slice(pg.cast::<u8>(), SIFT_RS_BLCKSZ);
                    let used = sift_table_f2::col_delta::watch_page_used(page_bytes);
                    let mut eb = SiftErrBuf::default();
                    if (*cut_pg_io).is_null() {
                        let mut cut = used;
                        host_call(|eb| {
                            crate::guard::run_ffi(eb, || {
                                sift_rs_col_delta_page_cut(
                                    pg.cast::<u8>(),
                                    from,
                                    spg,
                                    sk_fn,
                                    sk_ctx,
                                    &mut cut,
                                )
                            })
                        })?;
                        if spg == 0 {
                            host_call(|eb| {
                                crate::guard::run_ffi(eb, || {
                                    sift_rs_col_delta_collect_page_by_gen(
                                        pg.cast::<u8>(),
                                        from,
                                        cut,
                                        ops,
                                        for_gen_fn,
                                        for_gen_ctx,
                                    )
                                })
                            })?;
                        } else if !collect_page_checked(CollectPageCheckedArgs {
                            col: &mut *c,
                            pg: pg.cast::<u8>(),
                            from,
                            to: cut,
                            part_gen: spg,
                            ngranules: rng,
                            granule: sg,
                            ops,
                            eb: &mut eb,
                        })? {
                            *ok_out = false;
                            return Ok(());
                        }
                        if cut == used {
                            *ok_out = true;
                            return Ok(());
                        }
                        let copy =
                            host_alloc(ptr::null_mut(), SIFT_RS_BLCKSZ, 8, false).cast::<c_char>();
                        if copy.is_null() {
                            return Err(SiftError::oom(
                                "out of memory copying mapcache cut page",
                                String::new(),
                            ));
                        }
                        ptr::copy_nonoverlapping(pg, copy, SIFT_RS_BLCKSZ);
                        *cut_pg_io = copy;
                        *cut_blk_io = blk;
                        *cut_used_io = cut;
                        from = cut;
                    }
                    *ok_out = collect_page_checked(CollectPageCheckedArgs {
                        col: &mut *tail,
                        pg: pg.cast::<u8>(),
                        from,
                        to: used,
                        part_gen: rpg,
                        ngranules: rng,
                        granule: g,
                        ops: tail_ops,
                        eb: &mut eb,
                    })?;
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        }
    }
}
