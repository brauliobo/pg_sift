//! Format 2.1 `sift.facets()` over f2 columnar doc-values (`bm25_facet_f2.c` cutover).

use core::ffi::{c_int, c_void};
use core::ptr;
use std::collections::HashMap;

use sift_abi::SiftStatus;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;

use crate::bm25_engine::SiftTermFreq;
use crate::guard::{host_try, opt_slice};
use crate::r3_bm25_ffi::pg_a::facet::FacetRlsState;
pub(crate) use crate::r3_bm25_ffi::pg_a::facet_reduce::{FacetBufferState, FacetReduceState};
use crate::r3_bm25_ffi::pg_a::host_a::{
    bm25a_analyze_doc_try, bm25a_format_version, bm25a_index_close, bm25a_limit,
    bm25a_mcxt_create_try, bm25a_mcxt_delete_try, bm25a_mcxt_reset_try, bm25a_pfree,
    bm25a_phase_visit, bm25a_text_slice, bm25a_work_mem_kb,
};
use crate::r3_bm25_ffi::pg_a::host_b::{
    Bm25aHybridBatch, bm25a_facet_f2_chunk_run_try, bm25a_facet_f2_fetch_tag_try,
    bm25a_facet_f2_find_store_try, bm25a_facet_f2_tidbridge_add_try,
    bm25a_facet_f2_tidbridge_probe, bm25a_facet_stat_inc,
};
use crate::r3_bm25_ffi::pg_a::{block_sb, with_mcxt};

use sift_abi::format::SIFT_F2_FMT_2_1;
const LIMIT_FACET_CHUNK_SBS: c_int = 9;
const STAT_F2_CHUNKS: c_int = 6;
const STAT_F2_SBS: c_int = 7;
const STAT_F2_HITS: c_int = 8;
const STAT_F2_FALLBACKS: c_int = 9;
const VISIT_FLUSH_COUNTS: c_int = 8;

struct F2FacetState {
    mcxt: *mut c_void,
    rsinfo: *mut c_void,
    lim: i64,
    attno: i16,
    fan: *mut c_void,
    br: *mut c_void,
    rc: *mut c_void,
    bridge_bytes: usize,
    last_sb: u32,
    cutoff_sb: u32,
    chunk_sbs: u32,
    nsbs: u32,
    chunk_cut: bool,
    total: i64,
    counted: i64,
    counts: HashMap<Vec<u8>, i64>,
    counts_bytes: usize,
    reduce: Option<FacetReduceState>,
    err: Option<SiftError>,
}

impl F2FacetState {
    fn flush_counts(&mut self, last: bool) -> Result<(), SiftError> {
        unsafe { bm25a_phase_visit(VISIT_FLUSH_COUNTS) };
        if self.reduce.is_none() {
            self.reduce = Some(FacetReduceState::begin(
                self.mcxt,
                self.rsinfo,
                self.lim,
                !last,
                0,
            )?);
        }
        if let Some(red) = self.reduce.as_mut() {
            for (k, v) in self.counts.drain() {
                red.put(&k, v)?;
            }
        }
        self.counts_bytes = 0;
        Ok(())
    }

    fn add_value(&mut self, s: &[u8]) -> Result<(), SiftError> {
        let (mut terms, mut dl, mut nterms) = (ptr::null_mut::<SiftTermFreq>(), 0u32, 0);
        host_try(|eb| unsafe {
            bm25a_analyze_doc_try(
                self.fan,
                s.as_ptr(),
                s.len() as c_int,
                &mut terms,
                &mut dl,
                &mut nterms,
                eb,
            )
        })?;
        if nterms <= 0 {
            return Ok(());
        }
        let t0 = unsafe { &*terms };
        let tslice = unsafe { opt_slice(t0.term.cast::<u8>(), usize::from(t0.len)) };
        let mut added_new = false;
        if let Some(cnt) = self.counts.get_mut(tslice) {
            *cnt += 1;
        } else {
            self.counts_bytes += 272;
            self.counts.insert(tslice.to_vec(), 1);
            added_new = true;
        }
        self.counted += 1;
        if added_new && self.counts_bytes >= self.bridge_bytes / 2 {
            self.flush_counts(false)?;
        }
        Ok(())
    }

    fn add_page(
        &mut self,
        blk: u32,
        offmask: &[u64; SIFT_OFFMASK_WORDS],
    ) -> Result<bool, SiftError> {
        let sb = block_sb(blk);
        if self.nsbs == 0 || sb != self.last_sb {
            let mut br_bytes = 0usize;
            if self.nsbs > 0 {
                host_try(|eb| unsafe {
                    bm25a_facet_f2_tidbridge_add_try(self.br, 0, ptr::null(), &mut br_bytes, eb)
                })?;
                if self.nsbs == self.chunk_sbs || br_bytes >= self.bridge_bytes {
                    self.cutoff_sb = sb;
                    self.chunk_cut = true;
                    return Ok(false);
                }
            }
            self.last_sb = sb;
            self.nsbs += 1;
        }
        let mut _b = 0usize;
        host_try(|eb| unsafe {
            bm25a_facet_f2_tidbridge_add_try(self.br, blk, offmask.as_ptr(), &mut _b, eb)
        })?;
        Ok(true)
    }

    fn process_batch(&mut self, b: &Bm25aHybridBatch) -> Result<(), SiftError> {
        if b.n <= 0 {
            return Ok(());
        }
        let n = b.n as usize;
        let nw = (n + 63) / 64;
        let mut probed: Vec<u64> = Vec::new();
        let live: &[u64] = if b.has_score {
            unsafe { opt_slice(b.live, nw) }
        } else {
            probed.resize(nw.max(1), 0);
            let hits = unsafe {
                bm25a_facet_f2_tidbridge_probe(self.br, b.tid, b.live, b.n, probed.as_mut_ptr())
            };
            if hits == 0 {
                return Ok(());
            }
            &probed[..nw]
        };
        for (w, &word) in live.iter().enumerate() {
            let mut m = word;
            while m != 0 {
                let r = w * 64 + (m.trailing_zeros() as usize);
                m &= m - 1;
                let has_tag = !b.col_tag.is_null() && unsafe { *b.col_tag.add(r) } != 0;
                if has_tag {
                    let packed = unsafe { *b.tid.add(r) };
                    let (mut t, mut must_free) = (ptr::null_mut(), false);
                    host_try(|eb| unsafe {
                        bm25a_facet_f2_fetch_tag_try(
                            self.rc,
                            self.attno,
                            packed,
                            &mut t,
                            &mut must_free,
                            eb,
                        )
                    })?;
                    if !t.is_null() {
                        let (mut sp, mut sl) = (ptr::null(), 0);
                        unsafe { bm25a_text_slice(t, &mut sp, &mut sl) };
                        let add_res = self.add_value(unsafe { opt_slice(sp, sl.max(0) as usize) });
                        if must_free {
                            unsafe { bm25a_pfree(t) };
                        }
                        add_res?;
                    }
                } else {
                    let is_null = !b.col_isnull.is_null() && unsafe { *b.col_isnull.add(r) };
                    if !is_null {
                        let sp = unsafe { *b.col_s.add(r) };
                        let sl = unsafe { *b.col_slen.add(r) } as usize;
                        self.add_value(unsafe { opt_slice(sp.cast::<u8>(), sl) })?;
                    }
                }
            }
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn try_f2_facets(
    rsinfo: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    findex: *mut c_void,
    query: &[u8],
    lim: i64,
    nulls: bool,
    mcxt: *mut c_void,
) -> Result<bool, SiftError> {
    if unsafe { bm25a_format_version() } < c_int::from(SIFT_F2_FMT_2_1) {
        unsafe { bm25a_facet_stat_inc(STAT_F2_FALLBACKS, 1) };
        return Ok(false);
    }
    let (mut ok, mut attno, mut leaf, mut col_idx, mut ops, mut tquals, mut fan) = (
        false,
        0i16,
        -1,
        ptr::null_mut(),
        ptr::null(),
        ptr::null_mut(),
        ptr::null_mut(),
    );
    host_try(|eb| unsafe {
        bm25a_facet_f2_find_store_try(
            heap,
            findex,
            mcxt,
            &mut ok,
            &mut attno,
            &mut leaf,
            &mut col_idx,
            &mut ops,
            &mut tquals,
            &mut fan,
            eb,
        )
    })?;
    if !ok {
        unsafe { bm25a_facet_stat_inc(STAT_F2_FALLBACKS, 1) };
        return Ok(false);
    }

    let mut chunkcx = ptr::null_mut();
    host_try(|eb| unsafe {
        bm25a_mcxt_create_try(
            mcxt,
            c"sift f2 facet chunk".as_ptr(),
            true,
            &mut chunkcx,
            eb,
        )
    })?;
    let wm = unsafe { bm25a_work_mem_kb() }.max(0) as usize;
    let chunk_sbs = unsafe { bm25a_limit(LIMIT_FACET_CHUNK_SBS, u64::from(u32::MAX)) } as u32;
    let mut st = F2FacetState {
        mcxt,
        rsinfo,
        lim,
        attno,
        fan,
        br: ptr::null_mut(),
        rc: ptr::null_mut(),
        bridge_bytes: (wm * 1024 / 4).max(1024),
        last_sb: 0,
        cutoff_sb: 0,
        chunk_sbs,
        nsbs: 0,
        chunk_cut: false,
        total: 0,
        counted: 0,
        counts: HashMap::new(),
        counts_bytes: 0,
        reduce: None,
        err: None,
    };

    let run_res = (|| {
        let mut lo_sb = 0u32;
        loop {
            st.nsbs = 0;
            st.chunk_cut = false;
            st.br = ptr::null_mut();
            st.rc = ptr::null_mut();
            let st_ptr: *mut F2FacetState = &mut st;
            let chunk_res = with_mcxt(chunkcx, || {
                let emit_fn: Box<
                    dyn FnMut(u32, &[u64; SIFT_OFFMASK_WORDS]) -> Result<bool, SiftError>,
                > = Box::new(move |blk, mask| unsafe { &mut *st_ptr }.add_page(blk, mask));
                let mut rls = FacetRlsState::open(heap, ptr::null_mut(), chunkcx, emit_fn)?;
                struct F2PageCtx<'a> {
                    st: *mut F2FacetState,
                    rls: &'a mut Option<
                        FacetRlsState<
                            Box<
                                dyn FnMut(
                                    u32,
                                    &[u64; SIFT_OFFMASK_WORDS],
                                )
                                    -> Result<bool, SiftError>,
                            >,
                        >,
                    >,
                }
                unsafe extern "C" fn f2_page_cb(
                    arg: *mut c_void,
                    blk: u32,
                    offmask: *const u64,
                ) -> bool {
                    let ctx = unsafe { &mut *(arg.cast::<F2PageCtx<'_>>()) };
                    let st = unsafe { &mut *ctx.st };
                    let mut m = [0u64; SIFT_OFFMASK_WORDS];
                    m.copy_from_slice(unsafe { opt_slice(offmask, SIFT_OFFMASK_WORDS) });
                    let r = if let Some(rls) = ctx.rls.as_mut() {
                        rls.queue_page(blk, &m)
                    } else {
                        st.add_page(blk, &m)
                    };
                    match r {
                        Ok(more) => more,
                        Err(e) => {
                            st.err = Some(e);
                            false
                        }
                    }
                }
                unsafe extern "C" fn f2_rls_flush_cb(arg: *mut c_void) -> SiftStatus {
                    let ctx = unsafe { &mut *(arg.cast::<F2PageCtx<'_>>()) };
                    let st = unsafe { &mut *ctx.st };
                    if let Some(r) = ctx.rls.take() {
                        if let Err(e) = r.finish() {
                            st.err = Some(e);
                            return SiftStatus::ErrInvariant;
                        }
                    }
                    SiftStatus::Ok
                }
                unsafe extern "C" fn f2_sink_cb(arg: *mut c_void, b: *const Bm25aHybridBatch) {
                    let st = unsafe { &mut *(arg.cast::<F2FacetState>()) };
                    if st.err.is_some() {
                        return;
                    }
                    if let Err(e) = st.process_batch(unsafe { &*b }) {
                        st.err = Some(e);
                    }
                }
                let mut pctx = F2PageCtx {
                    st: st_ptr,
                    rls: &mut rls,
                };
                let mut ntids = 0u64;
                host_try(|eb| unsafe {
                    bm25a_facet_f2_chunk_run_try(
                        heap,
                        index,
                        col_idx,
                        ops,
                        tquals,
                        chunkcx,
                        query.as_ptr(),
                        query.len() as c_int,
                        lo_sb,
                        leaf,
                        f2_page_cb,
                        (&raw mut pctx).cast::<c_void>(),
                        f2_rls_flush_cb,
                        (&raw mut pctx).cast::<c_void>(),
                        f2_sink_cb,
                        st_ptr.cast::<c_void>(),
                        &mut (*st_ptr).br,
                        &mut (*st_ptr).rc,
                        &mut ntids,
                        eb,
                    )
                })?;
                if let Some(e) = unsafe { &mut *st_ptr }.err.take() {
                    return Err(e);
                }
                let st_mut = unsafe { &mut *st_ptr };
                st_mut.total += ntids as i64;
                if ntids > 0 {
                    unsafe {
                        bm25a_facet_stat_inc(STAT_F2_CHUNKS, 1);
                        bm25a_facet_stat_inc(STAT_F2_SBS, u64::from(st_mut.nsbs));
                    }
                }
                Ok(())
            });
            let _ = host_try(|eb| unsafe { bm25a_mcxt_reset_try(chunkcx, eb) });
            chunk_res?;
            if !st.chunk_cut {
                break;
            }
            if st.cutoff_sb <= lo_sb {
                return Err(SiftError::Invariant {
                    msg: format!("sift.facets f2 chunk made no progress at sb {lo_sb}"),
                });
            }
            lo_sb = st.cutoff_sb;
        }
        st.flush_counts(true)?;
        if let Some(red) = st.reduce.take() {
            let missing = if nulls { st.total - st.counted } else { 0 };
            red.finish(missing)?;
        }
        Ok(())
    })();

    let _ = host_try(|eb| unsafe { bm25a_mcxt_delete_try(chunkcx, eb) });
    if !col_idx.is_null() {
        unsafe { bm25a_index_close(col_idx, false) };
    }
    run_res?;
    unsafe { bm25a_facet_stat_inc(STAT_F2_HITS, 1) };
    Ok(true)
}
