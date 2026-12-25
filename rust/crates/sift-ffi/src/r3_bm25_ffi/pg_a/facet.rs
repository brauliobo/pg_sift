//! `sift.facets()` orchestration, chunked match collection, forward/dictionary
//! facet counting, and row-level security (RLS) batching (`bm25_facet.c` cutover).

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_TERM_BYTES;
use sift_bm25::facet_driver::{FacetChunkState, LiveView, ViewRef, merge_facet_dicts};
use sift_bm25::facet_logic::{forward_dict_threshold, qsb_lower_bound};
use sift_bm25::mig_heavy::facet_rls::{QueuedPage, RlsHost, decide_batch};
use sift_host::SiftError;

use crate::bm25_simd::SiftGrp;
use crate::flip1_bm25::chunk::sift_grp_and_count;
use crate::guard::{host_try, opt_slice};
use crate::r3_bm25_ffi::pg_a::facet_f2::{FacetBufferState, FacetReduceState, try_f2_facets};
use crate::r3_bm25_ffi::pg_a::host_a::{
    Bm25aFuncArgs, bm25a_budget_check_try, bm25a_datum_detoast_text_try, bm25a_fcinfo_inspect,
    bm25a_index_close, bm25a_limit, bm25a_mcxt_create_try, bm25a_mcxt_current,
    bm25a_mcxt_delete_try, bm25a_mcxt_mem_allocated, bm25a_mcxt_reset_try, bm25a_phase_visit,
    bm25a_rel_nblocks_try, bm25a_table_close, bm25a_text_slice, bm25a_work_mem_kb,
};
use crate::r3_bm25_ffi::pg_a::host_b::{
    bm25a_facet_dict_terms_try, bm25a_facet_eval_chunk_try, bm25a_facet_fseg_close_all,
    bm25a_facet_fseg_dict_begin_try, bm25a_facet_fseg_dict_next_try, bm25a_facet_fseg_open_all_try,
    bm25a_facet_fseg_page_live_try, bm25a_facet_fseg_post_close, bm25a_facet_fseg_post_open_try,
    bm25a_facet_fseg_post_seek_try, bm25a_facet_fseg_probe_end, bm25a_facet_fseg_probe_sb_try,
    bm25a_facet_fseg_term_info, bm25a_facet_fwd_close, bm25a_facet_fwd_open_try,
    bm25a_facet_fwd_visit_try, bm25a_facet_open_check_try, bm25a_facet_rls_close,
    bm25a_facet_rls_open_try, bm25a_facet_rls_spi_try, bm25a_facet_rls_version_try,
    bm25a_facet_sort_kb, bm25a_facet_srf_init_try, bm25a_facet_stat_inc,
    bm25a_facet_state_bind_try, bm25a_facet_state_close, bm25a_facet_state_open_try,
};
use crate::r3_bm25_ffi::pg_a::{check_interrupts, pg_ereport, status_from_err, with_mcxt};

const ERR_INVALID_PARAM: c_int = 2;
const LIMIT_FACET_CHUNK_SBS: c_int = 9;
const SIFT_FACET_RLS_BATCH: u32 = 4096;

const STAT_BINDS: c_int = 0;
const STAT_CHUNKS: c_int = 1;
const STAT_SUPERBLOCKS: c_int = 2;
const STAT_DICT_CHUNKS: c_int = 3;
const STAT_TERMS: c_int = 4;
const STAT_PEAK_BYTES: c_int = 5;

const VISIT_FACET_RESULTS: c_int = 4;
const VISIT_COUNT_FORWARD: c_int = 5;
const VISIT_COUNT_DICT: c_int = 6;
const VISIT_OPEN_STREAMS: c_int = 7;

/* ---- Row-Level Security (RLS) batcher ---- */

pub(crate) struct FacetRlsState<
    F: FnMut(u32, &[u64; SIFT_OFFMASK_WORDS]) -> Result<bool, SiftError>,
> {
    rls_ctx: *mut c_void,
    pages: Vec<QueuedPage>,
    nbits: u32,
    pub passed: i64,
    pub stopped: bool,
    emit: F,
}

impl<F: FnMut(u32, &[u64; SIFT_OFFMASK_WORDS]) -> Result<bool, SiftError>> FacetRlsState<F> {
    pub(crate) fn open(
        heap: *mut c_void,
        snap: *mut c_void,
        mcxt: *mut c_void,
        emit: F,
    ) -> Result<Option<Self>, SiftError> {
        let mut ctx = ptr::null_mut();
        host_try(|eb| unsafe { bm25a_facet_rls_open_try(heap, snap, mcxt, &mut ctx, eb) })?;
        if ctx.is_null() {
            return Ok(None);
        }
        Ok(Some(Self {
            rls_ctx: ctx,
            pages: Vec::new(),
            nbits: 0,
            passed: 0,
            stopped: false,
            emit,
        }))
    }

    fn decide(&mut self) -> Result<(), SiftError> {
        if self.pages.is_empty() {
            return Ok(());
        }
        struct PgRlsHost<'a, G> {
            rls_ctx: *mut c_void,
            emit: &'a mut G,
        }
        impl<G: FnMut(u32, &[u64; SIFT_OFFMASK_WORDS]) -> Result<bool, SiftError>> RlsHost
            for PgRlsHost<'_, G>
        {
            fn visible_version(&mut self, blk: u32, offset: u16) -> Result<u64, SiftError> {
                let mut v = 0u64;
                host_try(|eb| unsafe {
                    bm25a_facet_rls_version_try(self.rls_ctx, blk, offset, &mut v, eb)
                })?;
                Ok(v)
            }
            fn readable(&mut self, versions: &mut [u64]) -> Result<usize, SiftError> {
                let mut n = 0usize;
                host_try(|eb| unsafe {
                    bm25a_facet_rls_spi_try(
                        self.rls_ctx,
                        versions.as_mut_ptr(),
                        versions.len(),
                        &mut n,
                        eb,
                    )
                })?;
                Ok(n)
            }
            fn emit(
                &mut self,
                blk: u32,
                mask: &[u64; SIFT_OFFMASK_WORDS],
            ) -> Result<bool, SiftError> {
                (self.emit)(blk, mask)
            }
        }
        let mut host = PgRlsHost {
            rls_ctx: self.rls_ctx,
            emit: &mut self.emit,
        };
        let res = decide_batch(&mut host, &self.pages)?;
        self.passed += res.passed as i64;
        self.stopped = res.stopped;
        self.pages.clear();
        self.nbits = 0;
        Ok(())
    }

    pub(crate) fn queue_page(
        &mut self,
        blk: u32,
        mask: &[u64; SIFT_OFFMASK_WORDS],
    ) -> Result<bool, SiftError> {
        if self.stopped {
            return Ok(false);
        }
        self.pages.push(QueuedPage { blk, mask: *mask });
        for &w in mask {
            self.nbits += w.count_ones();
        }
        if self.nbits >= SIFT_FACET_RLS_BATCH {
            self.decide()?;
        }
        Ok(!self.stopped)
    }

    pub(crate) fn finish(mut self) -> Result<i64, SiftError> {
        if !self.stopped {
            self.decide()?;
        }
        let passed = self.passed;
        unsafe { bm25a_facet_rls_close(self.rls_ctx) };
        self.rls_ctx = ptr::null_mut();
        Ok(passed)
    }
}

impl<F: FnMut(u32, &[u64; SIFT_OFFMASK_WORDS]) -> Result<bool, SiftError>> Drop
    for FacetRlsState<F>
{
    fn drop(&mut self) {
        if !self.rls_ctx.is_null() {
            unsafe { bm25a_facet_rls_close(self.rls_ctx) };
            self.rls_ctx = ptr::null_mut();
        }
    }
}

/* ---- Main FacetSession ---- */

fn facet_budget_check(bytes: usize) -> Result<(), SiftError> {
    let wm = unsafe { bm25a_work_mem_kb() };
    host_try(|eb| unsafe {
        bm25a_budget_check_try(
            bytes,
            wm,
            c"sift.facets".as_ptr(),
            c"work_mem".as_ptr(),
            c"facet a keyword index with fewer matching rows, or raise work_mem".as_ptr(),
            eb,
        )
    })
}

fn view_to_grp(st: &FacetChunkState, v: ViewRef) -> Option<SiftGrp> {
    match v {
        ViewRef::Empty => None,
        ViewRef::Query(i) => {
            let q = &st.qsb[i];
            let rows = st.query_rows_for(i);
            Some(SiftGrp {
                gid: q.sb,
                w: 64,
                base: 0,
                n: 0,
                pages: q.pages,
                off: rows.as_ptr().cast::<u8>(),
            })
        }
        ViewRef::Filtered(s, i) => st.views[s][i].as_ref().map(|lv| SiftGrp {
            gid: lv.sb,
            w: 64,
            base: 0,
            n: 0,
            pages: lv.pages,
            off: lv.rows.as_ptr().cast::<u8>(),
        }),
    }
}

struct FacetSession {
    mcxt: *mut c_void,
    chunkcx: *mut c_void,
    tmpcx: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    findex: *mut c_void,
    rsinfo: *mut c_void,
    fc: FacetChunkState,
    total: i64,
    fsegs: *mut c_void,
    nseg: c_int,
    lim: i64,
    sort_kb: c_int,
    buffer: FacetBufferState,
    reduce: Option<FacetReduceState>,
    counted: i64,
    chunk_sbs: u32,
}

fn build_view_for(
    fc: &mut FacetChunkState,
    fsegs: *mut c_void,
    seg: usize,
    sb_idx: usize,
    check_budget: bool,
) -> Result<(Option<LiveView>, bool, usize), SiftError> {
    let wm = unsafe { bm25a_work_mem_kb() }.max(0) as usize;
    let mut probed = false;
    let res = fc.build_live_view(
        sb_idx,
        wm,
        check_budget,
        |sb| {
            let mut rc = -1i32;
            host_try(|eb| unsafe {
                bm25a_facet_fseg_probe_sb_try(fsegs, seg as c_int, sb, &mut rc, eb)
            })?;
            probed = rc > 0;
            Ok(match rc {
                x if x < 0 => None,
                0 => Some(false),
                _ => Some(true),
            })
        },
        |page| {
            let mut live = [0u64; 8];
            host_try(|eb| unsafe {
                bm25a_facet_fseg_page_live_try(fsegs, seg as c_int, page, live.as_mut_ptr(), eb)
            })?;
            Ok(live)
        },
    );
    if probed {
        unsafe { bm25a_facet_fseg_probe_end(fsegs, seg as c_int) };
    }
    let (lv, is_q, need) = res?;
    if !check_budget && lv.is_some() {
        facet_budget_check(fc.mem_bytes())?;
    }
    Ok((lv, is_q, need))
}

impl FacetSession {
    fn sample(&self) {
        let bytes = unsafe { bm25a_mcxt_mem_allocated(self.mcxt, true) } + self.fc.mem_bytes();
        unsafe { bm25a_facet_stat_inc(STAT_PEAK_BYTES, bytes as u64) };
    }

    fn ensure_reduce(&mut self, partial: bool, source_kb: c_int) -> Result<(), SiftError> {
        if self.reduce.is_none() {
            self.reduce = Some(FacetReduceState::begin(
                self.mcxt,
                self.rsinfo,
                self.lim,
                partial,
                source_kb,
            )?);
        }
        Ok(())
    }

    fn emit_term(&mut self, term: &[u8], count: i64) -> Result<(), SiftError> {
        self.counted += count;
        if let Some(r) = self.reduce.as_mut() {
            r.put(term, count)?;
        }
        Ok(())
    }

    fn prepare_fsegs(&mut self, fst: *mut c_void, dir_nsegs: c_int) -> Result<(), SiftError> {
        let cap = dir_nsegs.max(1) as usize;
        let mut dirty_flags = vec![false; cap];
        let mut nseg = 0;
        host_try(|eb| unsafe {
            bm25a_facet_fseg_open_all_try(
                self.findex,
                fst,
                self.chunkcx,
                &mut self.fsegs,
                dirty_flags.as_mut_ptr(),
                cap as c_int,
                &mut nseg,
                eb,
            )
        })?;
        self.nseg = nseg;
        let ns = nseg.max(0) as usize;
        let fsegs = self.fsegs;
        let wm = unsafe { bm25a_work_mem_kb() }.max(0) as usize;
        if let Some(extra_need) =
            self.fc
                .prepare_segments(&dirty_flags[..ns], wm, |fc, s, i, cb| {
                    build_view_for(fc, fsegs, s, i, cb)
                })?
        {
            facet_budget_check(self.fc.mem_bytes() + extra_need)?;
        }
        if self.fc.chunk_cut {
            self.total = self.fc.recompute_total();
        }
        Ok(())
    }

    fn count_forward(&mut self, fst: *mut c_void) -> Result<(), SiftError> {
        unsafe { bm25a_phase_visit(VISIT_COUNT_FORWARD) };
        let mut fwd = ptr::null_mut();
        host_try(|eb| unsafe { bm25a_facet_fwd_open_try(self.heap, self.findex, &mut fwd, eb) })?;
        let mut term_buf = [0u8; SIFT_MAX_TERM_BYTES];
        let mut tids: Vec<(u32, u16)> = Vec::new();
        self.fc.walk_tids(|blk, off| {
            tids.push((blk, off));
            Ok(())
        })?;
        let res = (|| {
            for (blk, off) in tids {
                check_interrupts()?;
                let mut tlen = 0;
                host_try(|eb| unsafe {
                    bm25a_facet_fwd_visit_try(
                        fwd,
                        fst,
                        self.tmpcx,
                        blk,
                        off,
                        term_buf.as_mut_ptr(),
                        &mut tlen,
                        eb,
                    )
                })?;
                if tlen > 0 {
                    self.emit_term(&term_buf[..(tlen as usize)], 1)?;
                }
            }
            Ok(())
        })();
        unsafe { bm25a_facet_fwd_close(fwd) };
        res
    }

    fn count_dict(&mut self, fst: *mut c_void, dir_nsegs: c_int) -> Result<(), SiftError> {
        unsafe {
            bm25a_phase_visit(VISIT_COUNT_DICT);
            bm25a_facet_stat_inc(STAT_DICT_CHUNKS, 1);
        }
        let cutoff = if self.fc.chunk_cut {
            self.fc.cutoff_sb
        } else {
            u32::MAX
        };
        if self.nseg < dir_nsegs {
            let mut hits: Vec<Vec<u8>> = Vec::new();
            let fc_ref = &self.fc;
            self.buffer.count(fst, cutoff, self.sort_kb, |key, term| {
                if fc_ref.query_has_key(key) {
                    hits.push(term.to_vec());
                }
                Ok(())
            })?;
            for t in hits {
                self.ensure_reduce(true, 0)?;
                self.emit_term(&t, 1)?;
            }
        }
        self.ensure_reduce(false, 0)?;
        unsafe { bm25a_phase_visit(VISIT_OPEN_STREAMS) };
        host_try(|eb| unsafe {
            bm25a_facet_fseg_dict_begin_try(self.fsegs, self.nseg, self.chunkcx, eb)
        })?;
        let ns = self.nseg.max(0) as usize;
        let fsegs = self.fsegs;
        let tmpcx = self.tmpcx;
        let fc = &mut self.fc;
        let reduce = &mut self.reduce;
        let counted = &mut self.counted;
        merge_facet_dicts(
            ns,
            |seg| {
                let (mut tp, mut tl, mut more) = (ptr::null(), 0, false);
                host_try(|eb| unsafe {
                    bm25a_facet_fseg_dict_next_try(
                        fsegs,
                        seg as c_int,
                        &mut tp,
                        &mut tl,
                        &mut more,
                        eb,
                    )
                })?;
                if more {
                    unsafe { bm25a_facet_stat_inc(STAT_TERMS, 1) };
                    Ok(Some(
                        unsafe { opt_slice(tp.cast::<u8>(), tl.max(0) as usize) }.to_vec(),
                    ))
                } else {
                    Ok(None)
                }
            },
            |seg| {
                check_interrupts()?;
                let (mut is_inline, mut keys_ptr, mut df) = (false, ptr::null(), 0u32);
                unsafe {
                    bm25a_facet_fseg_term_info(
                        fsegs,
                        seg as c_int,
                        &mut is_inline,
                        &mut keys_ptr,
                        &mut df,
                    );
                }
                if is_inline {
                    let keys = unsafe { opt_slice(keys_ptr, df as usize) };
                    return fc.count_inline(seg, keys, |f, s, i| {
                        let (lv, is_q, _) = build_view_for(f, fsegs, s, i, false)?;
                        Ok((lv, is_q))
                    });
                }
                let mut cur = ptr::null_mut();
                host_try(|eb| unsafe {
                    bm25a_facet_fseg_post_open_try(fsegs, seg as c_int, tmpcx, &mut cur, eb)
                })?;
                let res = (|| {
                    let mut count = 0i64;
                    let mut i = 0usize;
                    while i < fc.qsb.len() {
                        check_interrupts()?;
                        let sb = fc.qsb[i].sb;
                        let mut g = ptr::null();
                        host_try(|eb| unsafe {
                            bm25a_facet_fseg_post_seek_try(cur, sb, &mut g, eb)
                        })?;
                        if g.is_null() {
                            break;
                        }
                        let gid = unsafe { (*g).gid };
                        if gid > sb {
                            i = qsb_lower_bound(&fc.qsb, i + 1, gid);
                            continue;
                        }
                        let vref = fc.resolve_view(seg, i, |f, s, idx| {
                            let (lv, is_q, _) = build_view_for(f, fsegs, s, idx, false)?;
                            Ok((lv, is_q))
                        })?;
                        if let Some(qgrp) = view_to_grp(fc, vref) {
                            count += unsafe { sift_grp_and_count(&qgrp, g) } as i64;
                        }
                        i += 1;
                    }
                    Ok(count)
                })();
                unsafe { bm25a_facet_fseg_post_close(fsegs, seg as c_int, tmpcx) };
                res
            },
            |term, total| {
                *counted += total;
                if let Some(r) = reduce.as_mut() {
                    r.put(term, total)?;
                }
                Ok(())
            },
        )
    }

    fn want_forward(&self, fst: *mut c_void, lo_sb: u32) -> Result<bool, SiftError> {
        let hblks = if self.fc.chunk_cut {
            let mut nb = 0u32;
            host_try(|eb| unsafe { bm25a_rel_nblocks_try(self.heap, &mut nb, eb) })?;
            u64::from(nb)
        } else {
            0
        };
        let first_sb = self.fc.qsb.first().map_or(0, |q| q.sb);
        let thresh = forward_dict_threshold(
            self.fc.chunk_cut,
            self.fc.qsb.len() as i64,
            first_sb,
            self.fc.cutoff_sb,
            lo_sb,
            hblks,
            self.total,
        );
        let mut dterms = 0u64;
        host_try(|eb| unsafe {
            bm25a_facet_dict_terms_try(self.findex, fst, thresh, &mut dterms, eb)
        })?;
        Ok(thresh < dterms)
    }

    fn collect_matches(
        &mut self,
        plan: *mut c_void,
        snapshot: *mut c_void,
        lo_sb: u32,
    ) -> Result<(), SiftError> {
        let mut collectcx = ptr::null_mut();
        host_try(|eb| unsafe {
            bm25a_mcxt_create_try(
                self.chunkcx,
                c"sift facet collect".as_ptr(),
                true,
                &mut collectcx,
                eb,
            )
        })?;
        let res = with_mcxt(collectcx, || {
            let wm = unsafe { bm25a_work_mem_kb() }.max(0) as usize;
            let chunk_sbs = self.chunk_sbs;
            let fc_ptr: *mut FacetChunkState = &mut self.fc;
            let mut rls = FacetRlsState::open(self.heap, snapshot, collectcx, |blk, mask| {
                let fc = unsafe { &mut *fc_ptr };
                if !fc.add_page(blk, *mask, chunk_sbs, wm) {
                    return Ok(false);
                }
                facet_budget_check(fc.mem_bytes())?;
                Ok(true)
            })?;

            struct PageCtx<'a> {
                cb: &'a mut dyn FnMut(u32, &[u64; SIFT_OFFMASK_WORDS]) -> Result<bool, SiftError>,
                err: Option<SiftError>,
            }
            unsafe extern "C" fn page_trampoline(
                arg: *mut c_void,
                blk: u32,
                offmask: *const u64,
            ) -> bool {
                let ctx = unsafe { &mut *(arg.cast::<PageCtx<'_>>()) };
                let mut m = [0u64; SIFT_OFFMASK_WORDS];
                m.copy_from_slice(unsafe { opt_slice(offmask, SIFT_OFFMASK_WORDS) });
                match (ctx.cb)(blk, &m) {
                    Ok(more) => more,
                    Err(e) => {
                        ctx.err = Some(e);
                        false
                    }
                }
            }

            let mut total = 0i64;
            let mut page_fn = |blk: u32, mask: &[u64; SIFT_OFFMASK_WORDS]| {
                if let Some(r) = rls.as_mut() {
                    r.queue_page(blk, mask)
                } else {
                    let fc = unsafe { &mut *fc_ptr };
                    if !fc.add_page(blk, *mask, chunk_sbs, wm) {
                        return Ok(false);
                    }
                    facet_budget_check(fc.mem_bytes())?;
                    Ok(true)
                }
            };
            let mut pctx = PageCtx {
                cb: &mut page_fn,
                err: None,
            };
            host_try(|eb| unsafe {
                bm25a_facet_eval_chunk_try(
                    self.heap,
                    self.index,
                    plan,
                    collectcx,
                    lo_sb,
                    page_trampoline,
                    (&raw mut pctx).cast::<c_void>(),
                    &mut total,
                    eb,
                )
            })?;
            if let Some(e) = pctx.err.take() {
                return Err(e);
            }
            if let Some(r) = rls {
                total = r.finish()?;
            }
            if self.fc.chunk_cut {
                total = self.fc.recompute_total();
            }
            self.total = total;
            self.sample();
            Ok(())
        });
        let _ = host_try(|eb| unsafe { bm25a_mcxt_delete_try(collectcx, eb) });
        res
    }

    fn run(&mut self, query: &[u8], nulls: bool) -> Result<(), SiftError> {
        unsafe { bm25a_phase_visit(VISIT_FACET_RESULTS) };
        with_mcxt(self.mcxt, || {
            let (mut st, mut plan, mut snap) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            host_try(|eb| unsafe {
                bm25a_facet_state_bind_try(
                    self.index,
                    self.heap,
                    self.mcxt,
                    query.as_ptr(),
                    query.len() as c_int,
                    &mut st,
                    &mut plan,
                    &mut snap,
                    eb,
                )
            })?;
            unsafe { bm25a_facet_stat_inc(STAT_BINDS, 1) };
            let wm = unsafe { bm25a_work_mem_kb() };
            self.sort_kb = unsafe { bm25a_facet_sort_kb(256.min(wm / 4)) };
            let mut fst: *mut c_void = ptr::null_mut();
            let mut dir_nsegs = 0;
            let mut grand_total = 0i64;
            let mut lo_sb = 0u32;

            let loop_res = (|| {
                loop {
                    self.collect_matches(plan, snap, lo_sb)?;
                    if self.total == 0 {
                        break;
                    }
                    if fst.is_null() {
                        host_try(|eb| unsafe {
                            bm25a_facet_state_open_try(
                                self.findex,
                                self.mcxt,
                                &mut fst,
                                &mut dir_nsegs,
                                eb,
                            )
                        })?;
                    }
                    let mut use_forward = self.want_forward(fst, lo_sb)?;
                    if !use_forward {
                        self.prepare_fsegs(fst, dir_nsegs)?;
                        if self.fc.chunk_cut && !self.fc.qsb.is_empty() {
                            use_forward = self.want_forward(fst, lo_sb)?;
                        }
                    }
                    let chunk_cut = self.fc.chunk_cut;
                    let nqsb = self.fc.qsb.len() as u64;
                    let cutoff_sb = self.fc.cutoff_sb;
                    if use_forward || chunk_cut {
                        let skb = if chunk_cut && self.nseg < dir_nsegs {
                            self.sort_kb
                        } else {
                            0
                        };
                        self.ensure_reduce(true, skb)?;
                    }
                    unsafe {
                        bm25a_facet_stat_inc(STAT_CHUNKS, 1);
                        bm25a_facet_stat_inc(STAT_SUPERBLOCKS, nqsb);
                    }
                    grand_total += self.total;
                    let count_res = if use_forward {
                        with_mcxt(self.chunkcx, || self.count_forward(fst))
                    } else {
                        self.count_dict(fst, dir_nsegs)
                    };
                    self.sample();
                    if !self.fsegs.is_null() {
                        unsafe { bm25a_facet_fseg_close_all(self.fsegs, self.nseg) };
                        self.fsegs = ptr::null_mut();
                    }
                    count_res?;
                    if !chunk_cut {
                        break;
                    }
                    if cutoff_sb <= lo_sb {
                        return Err(SiftError::Invariant {
                            msg: format!("sift.facets chunk made no progress at sb {lo_sb}"),
                        });
                    }
                    lo_sb = cutoff_sb;
                    host_try(|eb| unsafe { bm25a_mcxt_reset_try(self.chunkcx, eb) })?;
                    self.fc.reset();
                    self.nseg = 0;
                    self.total = 0;
                }
                Ok(())
            })();

            self.buffer.close();
            if !fst.is_null() {
                unsafe { bm25a_facet_state_close(fst) };
            }
            unsafe { bm25a_facet_state_close(st) };
            let _ = host_try(|eb| unsafe { bm25a_mcxt_reset_try(self.chunkcx, eb) });
            loop_res?;
            if let Some(r) = self.reduce.take() {
                let missing = if nulls { grand_total - self.counted } else { 0 };
                r.finish(missing)?;
            }
            Ok(())
        })
    }
}

fn facet_counts_impl(fcinfo: *mut c_void) -> Result<(), SiftError> {
    host_try(|eb| unsafe { bm25a_facet_srf_init_try(fcinfo, eb) })?;
    let mut args = Bm25aFuncArgs::default();
    unsafe { bm25a_fcinfo_inspect(fcinfo, &mut args) };
    if args.isnull[0] || args.isnull[1] || args.isnull[2] {
        return Ok(());
    }
    let lim = if args.isnull[3] {
        -1i64
    } else {
        i64::from(args.vals[3] as i32)
    };
    if !args.isnull[3] && lim < 0 {
        return Err(pg_ereport(
            ERR_INVALID_PARAM,
            "the limit must not be negative",
            None,
            None,
        ));
    }
    let nulls = !args.isnull[4] && (args.vals[4] != 0);
    let mut q_text = ptr::null_mut();
    host_try(|eb| unsafe { bm25a_datum_detoast_text_try(args.vals[2], &mut q_text, eb) })?;
    let (mut qp, mut ql) = (ptr::null(), 0);
    unsafe { bm25a_text_slice(q_text, &mut qp, &mut ql) };
    let query_bytes = unsafe { opt_slice(qp, ql.max(0) as usize) }.to_vec();

    let cur_cx = unsafe { bm25a_mcxt_current() };
    let (mut mcxt, mut chunkcx, mut tmpcx) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    host_try(|eb| unsafe {
        bm25a_mcxt_create_try(cur_cx, c"sift facets".as_ptr(), true, &mut mcxt, eb)
    })?;
    host_try(|eb| unsafe {
        bm25a_mcxt_create_try(mcxt, c"sift facet chunk".as_ptr(), true, &mut chunkcx, eb)
    })?;
    host_try(|eb| unsafe {
        bm25a_mcxt_create_try(mcxt, c"sift facet value".as_ptr(), true, &mut tmpcx, eb)
    })?;

    let (mut index, mut findex, mut heap) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    let open_res = host_try(|eb| unsafe {
        bm25a_facet_open_check_try(
            fcinfo,
            args.vals[0] as u32,
            args.vals[1] as u32,
            &mut index,
            &mut findex,
            &mut heap,
            eb,
        )
    });
    if let Err(e) = open_res {
        let _ = host_try(|eb| unsafe { bm25a_mcxt_delete_try(mcxt, eb) });
        return Err(e);
    }

    let run_res = (|| {
        if lim == 0 {
            return Ok(());
        }
        if try_f2_facets(
            args.rsinfo,
            heap,
            index,
            findex,
            &query_bytes,
            lim,
            nulls,
            mcxt,
        )? {
            return Ok(());
        }
        let chunk_sbs = unsafe { bm25a_limit(LIMIT_FACET_CHUNK_SBS, u64::from(u32::MAX)) } as u32;
        let mut sess = FacetSession {
            mcxt,
            chunkcx,
            tmpcx,
            heap,
            index,
            findex,
            rsinfo: args.rsinfo,
            fc: FacetChunkState::default(),
            total: 0,
            fsegs: ptr::null_mut(),
            nseg: 0,
            lim,
            sort_kb: 64,
            buffer: FacetBufferState::default(),
            reduce: None,
            counted: 0,
            chunk_sbs,
        };
        sess.run(&query_bytes, nulls)
    })();

    unsafe {
        bm25a_table_close(heap, true);
        bm25a_index_close(findex, true);
        bm25a_index_close(index, true);
    }
    let _ = host_try(|eb| unsafe { bm25a_mcxt_delete_try(mcxt, eb) });
    run_res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_facet_counts(
    fcinfo: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || facet_counts_impl(fcinfo))
}
