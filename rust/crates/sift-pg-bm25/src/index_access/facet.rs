//! `sift.facets()` orchestration, chunked match collection, forward/dictionary
//! facet counting, and row-level security (RLS) batching.

use crate::index_access::facet_access::{
    facet_fwd_close_rs, facet_fwd_open_rs, facet_fwd_visit_rs, facet_rls_close_rs,
    facet_rls_spi_rs, facet_sort_kb_rs, facet_srf_init_rs,
};
use crate::index_access::facet_exec::{
    facet_dict_terms_rs, facet_eval_chunk_rs, facet_fseg_close_all_rs, facet_fseg_dict_begin_rs,
    facet_fseg_dict_next_rs, facet_fseg_open_all_rs, facet_fseg_page_live_rs,
    facet_fseg_post_close_rs, facet_fseg_post_open_rs, facet_fseg_probe_end_rs,
    facet_fseg_probe_sb_rs, facet_fseg_term_info_rs, facet_state_bind_rs, facet_state_open_rs,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_TERM_BYTES;
use sift_bm25::facet_driver::{FacetChunkState, LiveView, ViewRef, merge_facet_dicts};
use sift_bm25::facet_logic::{forward_dict_threshold, qsb_lower_bound};
use sift_bm25::mig_heavy::facet_rls::{QueuedPage, RlsHost, decide_batch};
use sift_host::SiftError;
use sift_pg_base::host_result;

use crate::chunk::sift_grp_and_count;
use crate::guard::opt_slice;
use crate::index_access::facet_f2::{FacetBufferState, FacetReduceState, try_f2_facets};
use crate::index_access::host::build::bm25a_facet_fseg_post_seek_try;
use crate::index_access::host::build::bm25a_facet_open_check_try;
use crate::index_access::host::build::bm25a_facet_rls_open_try;
use crate::index_access::host::build::bm25a_facet_rls_version_try;
use crate::index_access::host::build::bm25a_facet_stat_inc;
use crate::index_access::host::build::bm25a_facet_state_close;
use crate::index_access::host::system::Bm25aFuncArgs;
use crate::index_access::host::system::bm25a_budget_check_try;
use crate::index_access::host::system::bm25a_datum_detoast_text_try;
use crate::index_access::host::system::bm25a_fcinfo_inspect;
use crate::index_access::host::system::bm25a_index_close;
use crate::index_access::host::system::bm25a_limit;
use crate::index_access::host::system::bm25a_mcxt_current;
use crate::index_access::host::system::bm25a_mcxt_delete;
use crate::index_access::host::system::bm25a_mcxt_mem_allocated;
use crate::index_access::host::system::bm25a_mcxt_reset;
use crate::index_access::host::system::bm25a_phase_visit;
use crate::index_access::host::system::bm25a_rel_nblocks_try;
use crate::index_access::host::system::bm25a_table_close;
use crate::index_access::host::system::bm25a_text_slice;
use crate::index_access::host::system::bm25a_work_mem_kb;
use crate::index_access::{check_interrupts, pg_ereport, status_from_err, with_mcxt};
use sift_pg_core::bm25::simd::SiftGrp;

use crate::consts::{ERR_INVALID_PARAM, LIMIT_FACET_CHUNK_SBS};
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
        heap: *mut HostRel,
        snap: *mut sift_abi::HostSnap,
        mcxt: *mut sift_abi::HostMemCtx,
        emit: F,
    ) -> Result<Option<Self>, SiftError> {
        let ctx = unsafe { bm25a_facet_rls_open_try(heap, snap, mcxt) }?;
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
                let v = unsafe { bm25a_facet_rls_version_try(self.rls_ctx, blk, offset) }?;
                Ok(v)
            }
            fn readable(&mut self, versions: &mut [u64]) -> Result<usize, SiftError> {
                let mut n = 0usize;
                unsafe {
                    facet_rls_spi_rs(self.rls_ctx, versions.as_mut_ptr(), versions.len(), &mut n)
                }?;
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
        unsafe { facet_rls_close_rs(self.rls_ctx) };
        self.rls_ctx = ptr::null_mut();
        Ok(passed)
    }
}

impl<F: FnMut(u32, &[u64; SIFT_OFFMASK_WORDS]) -> Result<bool, SiftError>> Drop
    for FacetRlsState<F>
{
    fn drop(&mut self) {
        if !self.rls_ctx.is_null() {
            unsafe { facet_rls_close_rs(self.rls_ctx) };
            self.rls_ctx = ptr::null_mut();
        }
    }
}

/* ---- Main FacetSession ---- */

fn facet_budget_check(bytes: usize) -> Result<(), SiftError> {
    let wm = bm25a_work_mem_kb();
    unsafe {
        host_result!(bm25a_budget_check_try(
            bytes,
            wm,
            c"sift.facets".as_ptr(),
            c"work_mem".as_ptr(),
            c"facet a keyword index with fewer matching rows, or raise work_mem".as_ptr()
        ))
    }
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
    mcxt: *mut sift_abi::HostMemCtx,
    chunkcx: *mut sift_abi::HostMemCtx,
    tmpcx: *mut sift_abi::HostMemCtx,
    heap: *mut HostRel,
    index: *mut HostRel,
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
    let wm = bm25a_work_mem_kb().max(0) as usize;
    let mut probed = false;
    let res = fc.build_live_view(
        sb_idx,
        wm,
        check_budget,
        |sb| {
            let mut rc = -1i32;
            unsafe { facet_fseg_probe_sb_rs(fsegs, seg as c_int, sb, &mut rc) }?;
            probed = rc > 0;
            Ok(match rc {
                x if x < 0 => None,
                0 => Some(false),
                _ => Some(true),
            })
        },
        |page| {
            let mut live = [0u64; 8];
            unsafe { facet_fseg_page_live_rs(fsegs, seg as c_int, page, live.as_mut_ptr()) }?;
            Ok(live)
        },
    );
    if probed {
        unsafe { facet_fseg_probe_end_rs(fsegs, seg as c_int) };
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
        bm25a_facet_stat_inc(STAT_PEAK_BYTES, bytes as u64);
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
        unsafe {
            facet_fseg_open_all_rs(
                self.findex,
                fst,
                self.chunkcx,
                &mut self.fsegs,
                dirty_flags.as_mut_ptr(),
                cap as c_int,
                &mut nseg,
            )
        }?;
        self.nseg = nseg;
        let ns = nseg.max(0) as usize;
        let fsegs = self.fsegs;
        let wm = bm25a_work_mem_kb().max(0) as usize;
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
        bm25a_phase_visit(VISIT_COUNT_FORWARD);
        let mut fwd = ptr::null_mut();
        unsafe { facet_fwd_open_rs(self.heap, self.findex, &mut fwd) }?;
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
                unsafe {
                    facet_fwd_visit_rs(
                        fwd,
                        fst,
                        self.tmpcx,
                        blk,
                        off,
                        term_buf.as_mut_ptr(),
                        &mut tlen,
                    )
                }?;
                if tlen > 0 {
                    self.emit_term(&term_buf[..(tlen as usize)], 1)?;
                }
            }
            Ok(())
        })();
        unsafe { facet_fwd_close_rs(fwd) };
        res
    }

    fn count_dict(&mut self, fst: *mut c_void, dir_nsegs: c_int) -> Result<(), SiftError> {
        bm25a_phase_visit(VISIT_COUNT_DICT);
        bm25a_facet_stat_inc(STAT_DICT_CHUNKS, 1);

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
        bm25a_phase_visit(VISIT_OPEN_STREAMS);
        unsafe { facet_fseg_dict_begin_rs(self.fsegs, self.nseg, self.chunkcx) }?;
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
                unsafe {
                    facet_fseg_dict_next_rs(fsegs, seg as c_int, &mut tp, &mut tl, &mut more)
                }?;
                if more {
                    bm25a_facet_stat_inc(STAT_TERMS, 1);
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
                    facet_fseg_term_info_rs(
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
                unsafe { facet_fseg_post_open_rs(fsegs, seg as c_int, tmpcx, &mut cur) }?;
                let res = (|| {
                    let mut count = 0i64;
                    let mut i = 0usize;
                    while i < fc.qsb.len() {
                        check_interrupts()?;
                        let sb = fc.qsb[i].sb;
                        let g = unsafe { bm25a_facet_fseg_post_seek_try(cur, sb) }?;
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
                unsafe { facet_fseg_post_close_rs(fsegs, seg as c_int, tmpcx) };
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
            let nb = unsafe { bm25a_rel_nblocks_try(self.heap) }?;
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
        unsafe { facet_dict_terms_rs(self.findex, fst, thresh, &mut dterms) }?;
        Ok(thresh < dterms)
    }

    fn collect_matches(
        &mut self,
        plan: *mut c_void,
        snapshot: *mut sift_abi::HostSnap,
        lo_sb: u32,
    ) -> Result<(), SiftError> {
        let collectcx = super::create_child_mcxt(self.chunkcx, c"sift facet collect", true)?;
        let res = with_mcxt(collectcx, || {
            let wm = bm25a_work_mem_kb().max(0) as usize;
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
            let mut total = sift_pg_base::guard::host_out(0i64, |total, eb| unsafe {
                facet_eval_chunk_rs(
                    self.heap,
                    self.index,
                    plan,
                    collectcx,
                    lo_sb,
                    page_trampoline,
                    (&raw mut pctx).cast::<c_void>(),
                    total,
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
        unsafe { bm25a_mcxt_delete(collectcx) };
        res
    }

    fn run(&mut self, query: &[u8], nulls: bool) -> Result<(), SiftError> {
        bm25a_phase_visit(VISIT_FACET_RESULTS);
        with_mcxt(self.mcxt, || {
            let (mut st, mut plan, mut snap) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            unsafe {
                facet_state_bind_rs(
                    self.index,
                    self.heap,
                    self.mcxt,
                    query.as_ptr(),
                    query.len() as c_int,
                    &mut st,
                    &mut plan,
                    &mut snap,
                )
            }?;
            bm25a_facet_stat_inc(STAT_BINDS, 1);
            let wm = bm25a_work_mem_kb();
            self.sort_kb = facet_sort_kb_rs(256.min(wm / 4));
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
                        unsafe {
                            facet_state_open_rs(self.findex, self.mcxt, &mut fst, &mut dir_nsegs)
                        }?;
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

                    bm25a_facet_stat_inc(STAT_CHUNKS, 1);
                    bm25a_facet_stat_inc(STAT_SUPERBLOCKS, nqsb);

                    grand_total += self.total;
                    let count_res = if use_forward {
                        with_mcxt(self.chunkcx, || self.count_forward(fst))
                    } else {
                        self.count_dict(fst, dir_nsegs)
                    };
                    self.sample();
                    if !self.fsegs.is_null() {
                        unsafe { facet_fseg_close_all_rs(self.fsegs, self.nseg) };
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
                    unsafe { bm25a_mcxt_reset(self.chunkcx) };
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
            unsafe {
                bm25a_facet_state_close(st);
                bm25a_mcxt_reset(self.chunkcx);
            }
            loop_res?;
            if let Some(r) = self.reduce.take() {
                let missing = if nulls { grand_total - self.counted } else { 0 };
                r.finish(missing)?;
            }
            Ok(())
        })
    }
}

fn facet_counts_impl(fcinfo: *mut sift_abi::HostCallInfo) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        facet_srf_init_rs(fcinfo)?;
        let mut args = Bm25aFuncArgs::default();
        bm25a_fcinfo_inspect(fcinfo, &mut args);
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
        let q_text = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            bm25a_datum_detoast_text_try(args.vals[2], output, eb)
        })?;
        let (mut qp, mut ql) = (ptr::null(), 0);
        bm25a_text_slice(q_text, &mut qp, &mut ql);
        let query_bytes = opt_slice(qp, ql.max(0) as usize).to_vec();

        let cur_cx = bm25a_mcxt_current();
        let mcxt = super::create_child_mcxt(cur_cx, c"sift facets", true)?;
        let chunkcx = super::create_child_mcxt(mcxt, c"sift facet chunk", true)?;
        let tmpcx = super::create_child_mcxt(mcxt, c"sift facet value", true)?;

        let (mut index, mut findex, mut heap) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let open_res = host_result!(bm25a_facet_open_check_try(
            fcinfo,
            args.vals[0] as u32,
            args.vals[1] as u32,
            &mut index,
            &mut findex,
            &mut heap
        ));
        if let Err(e) = open_res {
            bm25a_mcxt_delete(mcxt);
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
            let chunk_sbs = bm25a_limit(LIMIT_FACET_CHUNK_SBS, u64::from(u32::MAX)) as u32;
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

        bm25a_table_close(heap, true);
        bm25a_index_close(findex.cast(), true);
        bm25a_index_close(index, true);

        bm25a_mcxt_delete(mcxt);
        run_res
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_facet_counts(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || facet_counts_impl(fcinfo))
}
