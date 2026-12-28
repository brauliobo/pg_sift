use crate::SiftTermInfo;
use crate::bm25::sift_facet_recheck_verify;
use crate::dict_read_api::{sift_dict_iter, sift_dict_iter_next};
use crate::dispatch::live::pg_dir_segs;
use crate::dispatch::seg::{seg_read_header, seg_sr_release};
use crate::eval::sift_state_close;
use crate::eval_abi::{CSiftIndexState, CSiftPlan, CSiftWbufDoc};
use crate::eval_api::{
    sift_eval_pages_ranges, sift_plan_bind, sift_plan_dir_version, sift_state_open,
    sift_state_query,
};
use crate::host::{
    check_interrupts, pg_alloc, pg_mcxt_current, pg_mcxt_reset, pg_mcxt_switch, pg_pfree,
    pg_spool_budget, pg_spool_close, pg_spool_read, pg_spool_rewind, pg_spool_write,
};
use crate::index_access::guarded_status;
use crate::index_access::host::build::Bm25aHybridBatch;
use crate::index_access::host::facet::bm25a_facet_stat_inc;
use crate::index_access::ranges_exec::check_st;
use crate::index_access::requests::Request;
use crate::index_access::{guarded_call, requests};
use crate::planner_maintenance::exports::{sift_wbuf_close, sift_wbuf_next, sift_wbuf_open};
use crate::posting_api::{sift_post_cursor, sift_post_open};
use crate::seg_abi::{
    CItemPointerData, CSiftDocChunk, CSiftSegment, SIFT_SEG_DIRTY, SIFT_TERM_INLINE,
};
use crate::seg_api::{sift_seg_docs, sift_seg_open};
use crate::seg_live_api::sift_seg_page_live;
use crate::segment::sift_seg_close;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::engine::{SIFT_TBR_COMPACT, SiftTidBridge};
use sift_pg_core::sys::root::tidbridge::{
    sift_tidbridge_add_page_mask, sift_tidbridge_bytes, sift_tidbridge_create,
};
use sift_pg_core::sys::root::tidbridge_probe::{sift_tidbridge_finalize, sift_tidbridge_probe_vec};
#[repr(C)]
pub(crate) struct FctSeg {
    seg: *mut CSiftSegment,
    iter: *mut c_void,
    term: *const c_char,
    len: c_int,
    info: SiftTermInfo,
    dc: CSiftDocChunk,
}
unsafe extern "C" fn fct_next_range(arg: *mut c_void, lo: *mut u32, hi: *mut u32) -> bool {
    unsafe {
        let f = &mut *arg.cast::<u32>();
        if *f == u32::MAX {
            return false;
        }
        *lo = *f;
        *hi = u32::MAX;
        *f = u32::MAX;
        true
    }
}
unsafe extern "C" fn fct_recheck_verify_tramp(
    arg: *mut c_void,
    tid: *mut CItemPointerData,
    want_doc: bool,
    doc: *mut *mut sift_abi::handles::Varlena,
) -> bool {
    unsafe { sift_facet_recheck_verify(arg, tid.cast(), want_doc, doc.cast()) }
}
#[inline]
fn fct_op9(sub: i64, fill: impl FnOnce(&mut requests::FacetRecheck)) -> requests::FacetRecheck {
    let mut a = requests::FacetRecheck {
        action: sub,
        ..Default::default()
    };
    fill(&mut a);
    let mut eb = SiftErrBuf::default();
    let st = unsafe { a.call(&mut eb) };
    check_st(st, &eb);
    a
}
pub(crate) struct FacetEvalChunkRsArgs<'a0, 'a1> {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) plan: *mut CSiftPlan,
    pub(crate) collectcx: *mut sift_abi::HostMemCtx,
    pub(crate) lo_sb: u32,
    pub(crate) page_cb: unsafe extern "C" fn(*mut c_void, u32, *const u64) -> bool,
    pub(crate) page_arg: *mut c_void,
    pub(crate) total_out: &'a0 mut i64,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn facet_eval_chunk_rs(
    FacetEvalChunkRsArgs {
        heap,
        index,
        plan,
        collectcx,
        lo_sb,
        page_cb,
        page_arg,
        total_out,
        err,
    }: FacetEvalChunkRsArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let old = pg_mcxt_switch(collectcx);
            let dir_ver = sift_plan_dir_version(plan);
            let res = fct_op9(0, |a| {
                a.heap = heap.cast();
                a.index = index.cast();
                a.value = u64::from(dir_ver);
            });
            let (rc, vis) = (res.recheck, res.visibility);
            let mut cur = lo_sb;
            *total_out = sift_eval_pages_ranges(
                plan,
                vis.cast(),
                Some(fct_recheck_verify_tramp),
                rc.cast(),
                Some(page_cb),
                page_arg,
                Some(fct_next_range),
                (&raw mut cur).cast(),
            );
            let _ = fct_op9(1, |a| a.heap = rc.cast());
            pg_mcxt_switch(old);
        })
    }
}
pub(crate) unsafe fn facet_wbuf_scan_rs(
    fst: *mut CSiftIndexState,
    cb: unsafe extern "C" fn(*mut c_void, u32, u16, *const u8, c_int) -> SiftStatus,
    ctx: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let st = &*fst;
            let mut nsegs = 0;
            let segs = pg_dir_segs(st.dir.cast(), &mut nsegs);
            let mcxt = pg_mcxt_current();
            let mut eb = SiftErrBuf::default();
            for i in 0..(nsegs.max(0) as usize) {
                let en = segs.add(i);
                if (*en).kind == SIFT_SEG_IMMUTABLE {
                    continue;
                }
                let r = sift_wbuf_open(st.index, en, mcxt, None, ptr::null_mut());
                let mut doc = CSiftWbufDoc::zero();
                while sift_wbuf_next(r, &mut doc) {
                    if let Err(ist) = check_interrupts(&mut eb) {
                        check_st(ist, &eb);
                    }
                    if doc.deleted || doc.nterms == 0 {
                        continue;
                    }
                    let rc = cb(
                        ctx,
                        doc.tid.block(),
                        doc.tid.ip_posid,
                        doc.terms,
                        c_int::from(*doc.len),
                    );
                    if rc != SiftStatus::Ok {
                        break;
                    }
                }
                sift_wbuf_close(r);
            }
        })
    }
}
pub(crate) struct FacetF2ChunkRunRsArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) col_idx: *mut c_void,
    pub(crate) ops: *const c_void,
    pub(crate) tquals: *mut c_void,
    pub(crate) chunkcx: *mut sift_abi::HostMemCtx,
    pub(crate) query: *const u8,
    pub(crate) qlen: c_int,
    pub(crate) lo_sb: u32,
    pub(crate) leaf: c_int,
    pub(crate) page_cb: unsafe extern "C" fn(*mut c_void, u32, *const u64) -> bool,
    pub(crate) page_arg: *mut c_void,
    pub(crate) rls_flush_cb: unsafe fn(*mut c_void) -> SiftStatus,
    pub(crate) rls_flush_arg: *mut c_void,
    pub(crate) sink_cb: unsafe extern "C" fn(*mut c_void, *const Bm25aHybridBatch),
    pub(crate) sink_arg: *mut c_void,
    pub(crate) br_slot: &'a0 mut *mut c_void,
    pub(crate) rc_slot: &'a1 mut *mut c_void,
    pub(crate) ntids_out: &'a2 mut u64,
    pub(crate) err: &'a3 mut SiftErrBuf,
}
pub(crate) unsafe fn facet_f2_chunk_run_rs(
    FacetF2ChunkRunRsArgs {
        heap,
        index,
        col_idx,
        ops,
        tquals,
        chunkcx,
        query,
        qlen,
        lo_sb,
        leaf,
        page_cb,
        page_arg,
        rls_flush_cb,
        rls_flush_arg,
        sink_cb,
        sink_arg,
        br_slot,
        rc_slot,
        ntids_out,
        err,
    }: FacetF2ChunkRunRsArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let ist = sift_state_open(index, chunkcx);
            let mut sq = sift_state_query(ist, query.cast(), qlen);
            let pl = sift_plan_bind(ist, &mut sq, 1, 0);
            let br = sift_tidbridge_create(chunkcx, usize::MAX, SIFT_TBR_COMPACT);
            let dir_ver = sift_plan_dir_version(pl);
            let res = fct_op9(0, |a| {
                a.heap = heap.cast();
                a.index = index.cast();
                a.value = u64::from(dir_ver);
            });
            let (rc, vis, snap) = (res.recheck, res.visibility, res.slot);
            *br_slot = br.cast();
            *rc_slot = rc.cast();
            let mut cur = lo_sb;
            let _ = sift_eval_pages_ranges(
                pl,
                vis.cast(),
                Some(fct_recheck_verify_tramp),
                rc.cast(),
                Some(page_cb),
                page_arg,
                Some(fct_next_range),
                (&raw mut cur).cast(),
            );
            let _ = rls_flush_cb(rls_flush_arg);
            sift_tidbridge_finalize(br);
            let ntids = (*br).ntids;
            *ntids_out = ntids;
            if ntids > 0 {
                let _ = fct_op9(3, |a| {
                    a.heap = heap.cast();
                    a.index = col_idx.cast();
                    a.context = ops.cast_mut().cast();
                    a.recheck = tquals.cast();
                    a.visibility = snap.cast();
                    a.slot = br.cast();
                    a.query = (sink_cb as *mut u8).cast();
                    a.state = sink_arg.cast();
                    a.count = i64::from(leaf);
                });
            }
            let _ = fct_op9(1, |a| a.heap = rc.cast());
            sift_state_close(ist);
            *br_slot = ptr::null_mut();
            *rc_slot = ptr::null_mut();
        })
    }
}
pub(crate) struct FacetStateBindRsArgs<'a0, 'a1, 'a2> {
    pub(crate) index: *mut HostRel,
    pub(crate) heap: *mut HostRel,
    pub(crate) mcxt: *mut sift_abi::HostMemCtx,
    pub(crate) query: *const u8,
    pub(crate) qlen: c_int,
    pub(crate) st_out: &'a0 mut *mut c_void,
    pub(crate) plan_out: &'a1 mut *mut c_void,
    pub(crate) snap_out: &'a2 mut *mut sift_abi::HostSnap,
}
pub(crate) unsafe fn facet_state_bind_rs(
    FacetStateBindRsArgs {
        index,
        heap,
        mcxt,
        query,
        qlen,
        st_out,
        plan_out,
        snap_out,
    }: FacetStateBindRsArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let ist = sift_state_open(index, mcxt);
            let mut q = sift_state_query(ist, query.cast(), qlen);
            let snap = fct_op9(2, |a| a.heap = heap.cast()).context;
            *st_out = ist.cast();
            *plan_out = sift_plan_bind(ist, &mut q, 1, 0).cast();
            *snap_out = snap.cast();
        })
    }
}
pub(crate) unsafe fn facet_state_open_rs(
    findex: *mut c_void,
    mcxt: *mut sift_abi::HostMemCtx,
    st_out: &mut *mut c_void,
    nsegs_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let ist = sift_state_open(findex.cast(), mcxt);
            let mut nsegs = 0;
            let _ = pg_dir_segs((*ist).dir.cast(), &mut nsegs);
            *st_out = ist.cast();
            *nsegs_out = nsegs;
        })
    }
}
pub(crate) unsafe fn facet_dict_terms_rs(
    findex: *mut c_void,
    fst: *mut CSiftIndexState,
    cap: u64,
    terms_out: &mut u64,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let st = &*fst.cast::<CSiftIndexState>();
            let mut nsegs = 0;
            let segs = pg_dir_segs(st.dir.cast(), &mut nsegs);
            let mut n = 0u64;
            let mut eb = SiftErrBuf::default();
            for i in 0..(nsegs.max(0) as usize) {
                let en = segs.add(i);
                if (*en).kind == SIFT_SEG_IMMUTABLE {
                    let mut h = ptr::null_mut();
                    check_st(seg_read_header(findex.cast(), en, &mut h, &mut eb), &eb);
                    n += (*h).nterms;
                    pg_pfree(h);
                    if n > cap {
                        break;
                    }
                }
            }
            *terms_out = n;
        })
    }
}
pub(crate) unsafe fn facet_fseg_open_all_rs(
    findex: *mut c_void,
    fst: *mut CSiftIndexState,
    chunkcx: *mut sift_abi::HostMemCtx,
    fsegs_out: &mut *mut c_void,
    dirty_out: *mut bool,
    cap: c_int,
    nseg_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let st = &*fst.cast::<CSiftIndexState>();
            let mut nsegs = 0;
            let segs = pg_dir_segs(st.dir.cast(), &mut nsegs);
            let mut raw = ptr::null_mut();
            let mut eb = SiftErrBuf::default();
            check_st(
                pg_alloc(
                    chunkcx,
                    (nsegs.max(1) as usize) * size_of::<FctSeg>(),
                    true,
                    false,
                    &mut raw,
                    &mut eb,
                ),
                &eb,
            );
            let fs = raw.cast::<FctSeg>();
            let mut n = 0usize;
            for i in 0..(nsegs.max(0) as usize) {
                let en = segs.add(i);
                if (*en).kind != SIFT_SEG_IMMUTABLE {
                    continue;
                }
                (*fs.add(n)).seg = sift_seg_open(findex.cast(), en, chunkcx);
                if n < cap.max(0) as usize {
                    *dirty_out.add(n) = ((*en).flags & SIFT_SEG_DIRTY) != 0;
                }
                n += 1;
            }
            *fsegs_out = raw;
            *nseg_out = n as c_int;
        })
    }
}
pub(crate) unsafe fn facet_fseg_close_all_rs(fsegs: *mut FctSeg, nseg: c_int) {
    unsafe {
        let fs = fsegs.cast::<FctSeg>();
        for i in 0..(nseg.max(0) as usize) {
            sift_seg_close((*fs.add(i)).seg);
        }
    }
}
pub(crate) unsafe fn facet_fseg_probe_sb_rs(
    fsegs: *mut FctSeg,
    seg_idx: c_int,
    sb: u32,
    rc_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let fs = &mut *fsegs.cast::<FctSeg>().add(seg_idx as usize);
            if !sift_seg_docs(fs.seg, sb, &mut fs.dc) {
                seg_sr_release(&raw mut (*fs.seg).sr);
                *rc_out = -1;
            } else if !fs.dc.dirty {
                seg_sr_release(&raw mut (*fs.seg).sr);
                *rc_out = 0;
            } else {
                *rc_out = 1;
            }
        })
    }
}
pub(crate) unsafe fn facet_fseg_page_live_rs(
    fsegs: *mut FctSeg,
    seg_idx: c_int,
    page: c_int,
    live_out: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let fs = &mut *fsegs.cast::<FctSeg>().add(seg_idx as usize);
            sift_seg_page_live(fs.seg, &fs.dc, page, live_out);
        })
    }
}
pub(crate) unsafe fn facet_fseg_probe_end_rs(fsegs: *mut FctSeg, seg_idx: c_int) {
    unsafe {
        let fs = &*fsegs.cast::<FctSeg>().add(seg_idx as usize);
        seg_sr_release(&raw mut (*fs.seg).sr);
    }
}
pub(crate) unsafe fn facet_fseg_dict_begin_rs(
    fsegs: *mut FctSeg,
    nseg: c_int,
    chunkcx: *mut sift_abi::HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let fs = fsegs.cast::<FctSeg>();
            for i in 0..(nseg.max(0) as usize) {
                let f = &mut *fs.add(i);
                f.iter = sift_dict_iter((*f.seg).dict.cast(), ptr::null(), 0, chunkcx).cast();
            }
        })
    }
}
pub(crate) unsafe fn facet_fseg_dict_next_rs(
    fsegs: *mut FctSeg,
    seg_idx: c_int,
    term_out: &mut *const c_char,
    len_out: &mut c_int,
    more_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let fs = &mut *fsegs.cast::<FctSeg>().add(seg_idx as usize);
            let ok = sift_dict_iter_next(
                fs.iter.cast(),
                (&raw mut fs.term),
                &raw mut fs.len,
                &raw mut fs.info,
            );
            seg_sr_release(&raw mut (*fs.seg).sr);
            *term_out = fs.term;
            *len_out = fs.len;
            *more_out = ok;
        })
    }
}
pub(crate) unsafe fn facet_fseg_term_info_rs(
    fsegs: *mut FctSeg,
    seg_idx: c_int,
    is_inline_out: &mut bool,
    keys_out: &mut *const u64,
    df_out: &mut u32,
) {
    unsafe {
        let fs = &*fsegs.cast::<FctSeg>().add(seg_idx as usize);
        *is_inline_out = (fs.info.flags & SIFT_TERM_INLINE) != 0;
        *keys_out = fs.info.inline_keys.as_ptr();
        *df_out = fs.info.df;
    }
}
pub(crate) unsafe fn facet_fseg_post_open_rs(
    fsegs: *mut FctSeg,
    seg_idx: c_int,
    tmpcx: *mut sift_abi::HostMemCtx,
    cur_out: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let fs = &mut *fsegs.cast::<FctSeg>().add(seg_idx as usize);
            let pc = sift_post_open((&raw mut (*fs.seg).sr), &raw const fs.info, tmpcx);
            *cur_out = sift_post_cursor(pc).cast();
        })
    }
}
pub(crate) unsafe fn facet_fseg_post_close_rs(
    fsegs: *mut FctSeg,
    seg_idx: c_int,
    tmpcx: *mut sift_abi::HostMemCtx,
) {
    unsafe {
        let fs = &*fsegs.cast::<FctSeg>().add(seg_idx as usize);
        seg_sr_release(&raw mut (*fs.seg).sr);
        pg_mcxt_reset(tmpcx);
    }
}
pub(crate) struct FacetReduceSpoolOpRsArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) op: c_int,
    pub(crate) kb: c_int,
    pub(crate) term: *const u8,
    pub(crate) term_len: c_int,
    pub(crate) count: i64,
    pub(crate) state_slot: &'a0 mut *mut c_void,
    pub(crate) out_buf: *mut u8,
    pub(crate) out_len: &'a1 mut c_int,
    pub(crate) out_count: &'a2 mut i64,
    pub(crate) err: &'a3 mut SiftErrBuf,
}
pub(crate) unsafe fn facet_reduce_spool_op_rs(
    FacetReduceSpoolOpRsArgs {
        op,
        kb,
        term,
        term_len,
        count,
        state_slot,
        out_buf,
        out_len,
        out_count,
        err,
    }: FacetReduceSpoolOpRsArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        if op == 6 {
            return pg_spool_budget(kb as usize, state_slot, err);
        }
        if op == 7 {
            crate::try_status!(pg_spool_write(
                *state_slot,
                (&raw const count).cast(),
                size_of::<i64>(),
                err,
            ));
            crate::try_status!(pg_spool_write(
                *state_slot,
                (&raw const term_len).cast(),
                size_of::<c_int>(),
                err,
            ));
            return pg_spool_write(*state_slot, term.cast(), term_len as usize, err);
        }
        if op == 8 {
            let len = sift_pg_core::sys::runtime::spool::sift_spool_len((*state_slot).cast());
            *out_count = len as i64;
            bm25a_facet_stat_inc(20, len);
            return pg_spool_rewind(*state_slot, err);
        }
        if op == 9 {
            let mut cnt = 0i64;
            let mut ln: c_int = 0;
            crate::try_status!(pg_spool_read(
                *state_slot,
                (&raw mut cnt).cast(),
                size_of::<i64>(),
                err
            ));
            let st2 = pg_spool_read(*state_slot, (&raw mut ln).cast(), size_of::<c_int>(), err);
            if st2 != SiftStatus::Ok {
                return st2;
            }
            let st3 = pg_spool_read(*state_slot, out_buf.cast(), ln as usize, err);
            if st3 == SiftStatus::Ok {
                *out_count = cnt;
                *out_len = ln;
            }
            return st3;
        }
        if op == 10 && !(*state_slot).is_null() {
            pg_spool_close(*state_slot);
            *state_slot = ptr::null_mut();
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn facet_f2_tidbridge_add_rs(
    br: *mut SiftTidBridge,
    blk: u32,
    offmask: *const u64,
    bytes_out: &mut usize,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let b = br.cast::<SiftTidBridge>();
            if !offmask.is_null() {
                sift_tidbridge_add_page_mask(b, blk, offmask);
            }
            *bytes_out = sift_tidbridge_bytes(b);
        })
    }
}
pub(crate) unsafe fn facet_f2_tidbridge_probe_rs(
    br: *mut SiftTidBridge,
    tid: *const u64,
    live: *const u64,
    n: c_int,
    probed_out: *mut u64,
) -> c_int {
    unsafe {
        sift_tidbridge_probe_vec(
            br.cast::<SiftTidBridge>(),
            tid,
            live,
            n,
            probed_out,
            ptr::null_mut(),
        )
    }
}
