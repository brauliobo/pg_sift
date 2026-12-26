//! Rust orchestration for BM25 facets: eval chunk, wbuf scan, F2 chunk run,
//! `FctSeg` segment/dict/posting handles, spool handoff, and TidBridge helpers.
//!
//! Replaces ~430 C LOC formerly in `src/host_pg/bm25_pg_a_facet.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25::eval::sift_state_close;
use crate::bm25::eval_abi::{CSiftIndexState, CSiftPlan, CSiftWbufDoc};
use crate::bm25::eval_api::{
    sift_eval_pages_ranges, sift_plan_bind, sift_plan_dir_version, sift_state_open,
    sift_state_query,
};
use crate::bm25::host::{
    check_interrupts, r3_host_alloc, r3_host_mcxt_current, r3_host_mcxt_reset, r3_host_mcxt_switch,
    r3_host_pfree, r3_host_spool_budget, r3_host_spool_close, r3_host_spool_len,
    r3_host_spool_read, r3_host_spool_rewind, r3_host_spool_write,
};
use crate::bm25::host_ops::live_ops::r3_host_dir_segs;
use crate::bm25::host_ops::seg_ops::{r3_seg_read_header, r3_seg_sr_release};
use crate::bm25::pg_a::guarded_status;
use crate::bm25::pg_a::host_a::Bm25aCall;
use crate::bm25::pg_a::host_b::Bm25aHybridBatch;
use crate::bm25::pg_a::host_ext_a::bm25a_leaf_facet;
use crate::bm25::pg_a::host_facet::bm25a_facet_stat_inc;
use crate::bm25::pg_a::ranges_exec::check_st;
use crate::bm25::pg_b::exports::{sift_wbuf_close, sift_wbuf_next, sift_wbuf_open};
use crate::bm25::seg_abi::{
    CItemPointerData, CSiftDocChunk, CSiftSegment, SIFT_SEG_DIRTY, SIFT_TERM_INLINE,
};
use crate::bm25::seg_api::{sift_seg_docs, sift_seg_open};
use crate::bm25::seg_live_api::sift_seg_page_live;
use crate::bm25::segment::sift_seg_close;
use crate::flip1_bm25::SiftTermInfo;
use crate::flip1_bm25::dict_read_api::{sift_dict_iter, sift_dict_iter_next};
use crate::flip1_bm25::posting_api::{sift_post_cursor, sift_post_open};
use crate::flip7_core_root::tidbridge::{
    SIFT_TBR_COMPACT, SiftTidBridge, sift_tidbridge_add_page_mask, sift_tidbridge_bytes,
    sift_tidbridge_create,
};
use crate::flip7_core_root::tidbridge_probe::{sift_tidbridge_finalize, sift_tidbridge_probe_vec};
use crate::r3_core_ffi::crt::sql_misc::sift_facet_recheck_verify;

#[repr(C)]
struct FctSeg {
    seg: *mut CSiftSegment,
    iter: *mut c_void,
    term: *const c_char,
    len: c_int,
    info: SiftTermInfo,
    dc: CSiftDocChunk,
}

unsafe extern "C" fn fct_next_range(arg: *mut c_void, lo: *mut u32, hi: *mut u32) -> bool {
    // SAFETY: `arg` points to a local `u32` cursor.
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
    doc: *mut *mut c_void,
) -> bool {
    // SAFETY: delegates to `sift_facet_recheck_verify`.
    unsafe { sift_facet_recheck_verify(arg, tid.cast(), want_doc, doc) }
}

#[inline]
unsafe fn fct_op9(sub: i64, fill: impl FnOnce(&mut Bm25aCall)) -> Bm25aCall {
    let mut a = Bm25aCall::default();
    a.i[0] = sub;
    fill(&mut a);
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `bm25a_leaf_facet(9, ...)` is a `SIFT_HOST_TRY`-guarded leaf.
    let st = unsafe { bm25a_leaf_facet(9, &mut a, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_st(st, &eb) };
    a
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn facet_eval_chunk_rs(
    heap: *mut c_void,
    index: *mut c_void,
    plan: *mut c_void,
    collectcx: *mut c_void,
    lo_sb: u32,
    page_cb: unsafe extern "C" fn(*mut c_void, u32, *const u64) -> bool,
    page_arg: *mut c_void,
    total_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs chunk evaluation inside `SIFT_HOST_TRY` with zero live `Drop` locals.
    unsafe {
        guarded_status(err, || {
            let old = r3_host_mcxt_switch(collectcx);
            let dir_ver = sift_plan_dir_version(plan.cast::<CSiftPlan>());
            let res = fct_op9(0, |a| {
                a.p[0] = heap;
                a.p[1] = index;
                a.u[0] = u64::from(dir_ver);
            });
            let (rc, vis) = (res.p[3], res.p[4]);
            let mut cur = lo_sb;
            *total_out = sift_eval_pages_ranges(
                plan.cast::<CSiftPlan>(),
                vis,
                Some(fct_recheck_verify_tramp),
                rc,
                Some(page_cb),
                page_arg,
                Some(fct_next_range),
                (&raw mut cur).cast(),
            );
            let _ = fct_op9(1, |a| a.p[0] = rc);
            r3_host_mcxt_switch(old);
        })
    }
}

pub(crate) unsafe fn facet_wbuf_scan_rs(
    fst: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void, u32, u16, *const u8, c_int) -> SiftStatus,
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: iterates wbuf segments in `fst->dir` inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let st = &*fst.cast::<CSiftIndexState>();
            let mut nsegs = 0;
            let segs = r3_host_dir_segs(st.dir, &mut nsegs);
            let mcxt = r3_host_mcxt_current();
            let mut eb = SiftErrBuf::zeroed();
            for i in 0..(nsegs.max(0) as usize) {
                let en = segs.add(i);
                if (*en).kind == SIFT_SEG_IMMUTABLE {
                    continue;
                }
                let r = sift_wbuf_open(st.index, en, mcxt, None, ptr::null_mut());
                let mut doc = CSiftWbufDoc::zeroed();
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn facet_f2_chunk_run_rs(
    heap: *mut c_void,
    index: *mut c_void,
    col_idx: *mut c_void,
    ops: *const c_void,
    tquals: *mut c_void,
    chunkcx: *mut c_void,
    query: *const u8,
    qlen: c_int,
    lo_sb: u32,
    leaf: c_int,
    page_cb: unsafe extern "C" fn(*mut c_void, u32, *const u64) -> bool,
    page_arg: *mut c_void,
    rls_flush_cb: unsafe extern "C" fn(*mut c_void) -> SiftStatus,
    rls_flush_arg: *mut c_void,
    sink_cb: unsafe extern "C" fn(*mut c_void, *const Bm25aHybridBatch),
    sink_arg: *mut c_void,
    br_slot: *mut *mut c_void,
    rc_slot: *mut *mut c_void,
    ntids_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: orchestrates F2 facet chunk inside `SIFT_HOST_TRY` with zero `Drop` locals.
    unsafe {
        guarded_status(err, || {
            let ist = sift_state_open(index, chunkcx);
            let mut sq = sift_state_query(ist, query.cast(), qlen);
            let pl = sift_plan_bind(ist, &mut sq, 1, 0);
            let br = sift_tidbridge_create(chunkcx.cast(), usize::MAX, SIFT_TBR_COMPACT);
            let dir_ver = sift_plan_dir_version(pl);
            let res = fct_op9(0, |a| {
                a.p[0] = heap;
                a.p[1] = index;
                a.u[0] = u64::from(dir_ver);
            });
            let (rc, vis, snap) = (res.p[3], res.p[4], res.p[5]);
            *br_slot = br.cast();
            *rc_slot = rc;
            let mut cur = lo_sb;
            let _ = sift_eval_pages_ranges(
                pl,
                vis,
                Some(fct_recheck_verify_tramp),
                rc,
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
                    a.p = [
                        heap,
                        col_idx,
                        ops.cast_mut(),
                        tquals,
                        snap,
                        br.cast(),
                        sink_cb as *mut c_void,
                        sink_arg,
                    ];
                    a.i[1] = i64::from(leaf);
                });
            }
            let _ = fct_op9(1, |a| a.p[0] = rc);
            sift_state_close(ist);
            *br_slot = ptr::null_mut();
            *rc_slot = ptr::null_mut();
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn facet_state_bind_rs(
    index: *mut c_void,
    heap: *mut c_void,
    mcxt: *mut c_void,
    query: *const u8,
    qlen: c_int,
    st_out: *mut *mut c_void,
    plan_out: *mut *mut c_void,
    snap_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: binds query plan and predicate-locks `heap` inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let ist = sift_state_open(index, mcxt);
            let mut q = sift_state_query(ist, query.cast(), qlen);
            let snap = fct_op9(2, |a| a.p[0] = heap).p[2];
            *st_out = ist.cast();
            *plan_out = sift_plan_bind(ist, &mut q, 1, 0).cast();
            *snap_out = snap;
        })
    }
}

pub(crate) unsafe fn facet_state_open_rs(
    findex: *mut c_void,
    mcxt: *mut c_void,
    st_out: *mut *mut c_void,
    nsegs_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: opens index state inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let ist = sift_state_open(findex, mcxt);
            let mut nsegs = 0;
            let _ = r3_host_dir_segs((*ist).dir, &mut nsegs);
            *st_out = ist.cast();
            *nsegs_out = nsegs;
        })
    }
}

pub(crate) unsafe fn facet_dict_terms_rs(
    findex: *mut c_void,
    fst: *mut c_void,
    cap: u64,
    terms_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: sums `nterms` across immutable segment headers inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let st = &*fst.cast::<CSiftIndexState>();
            let mut nsegs = 0;
            let segs = r3_host_dir_segs(st.dir, &mut nsegs);
            let mut n = 0u64;
            let mut eb = SiftErrBuf::zeroed();
            for i in 0..(nsegs.max(0) as usize) {
                let en = segs.add(i);
                if (*en).kind == SIFT_SEG_IMMUTABLE {
                    let mut h = ptr::null_mut();
                    check_st(r3_seg_read_header(findex, en, &mut h, &mut eb), &eb);
                    n += (*h).nterms;
                    r3_host_pfree(h.cast());
                    if n > cap {
                        break;
                    }
                }
            }
            *terms_out = n;
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn facet_fseg_open_all_rs(
    findex: *mut c_void,
    fst: *mut c_void,
    chunkcx: *mut c_void,
    fsegs_out: *mut *mut c_void,
    dirty_out: *mut bool,
    cap: c_int,
    nseg_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates `FctSeg` array in `chunkcx` and opens immutable segments.
    unsafe {
        guarded_status(err, || {
            let st = &*fst.cast::<CSiftIndexState>();
            let mut nsegs = 0;
            let segs = r3_host_dir_segs(st.dir, &mut nsegs);
            let mut raw = ptr::null_mut();
            let mut eb = SiftErrBuf::zeroed();
            check_st(
                r3_host_alloc(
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
                (*fs.add(n)).seg = sift_seg_open(findex, en, chunkcx);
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

pub(crate) unsafe fn facet_fseg_close_all_rs(fsegs: *mut c_void, nseg: c_int) {
    // SAFETY: closes each opened `CSiftSegment`.
    unsafe {
        let fs = fsegs.cast::<FctSeg>();
        for i in 0..(nseg.max(0) as usize) {
            sift_seg_close((*fs.add(i)).seg);
        }
    }
}

pub(crate) unsafe fn facet_fseg_probe_sb_rs(
    fsegs: *mut c_void,
    seg_idx: c_int,
    sb: u32,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: probes segment doc chunk for `sb` inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let fs = &mut *fsegs.cast::<FctSeg>().add(seg_idx as usize);
            if !sift_seg_docs(fs.seg, sb, &mut fs.dc) {
                r3_seg_sr_release(&raw mut (*fs.seg).sr);
                *rc_out = -1;
            } else if !fs.dc.dirty {
                r3_seg_sr_release(&raw mut (*fs.seg).sr);
                *rc_out = 0;
            } else {
                *rc_out = 1;
            }
        })
    }
}

pub(crate) unsafe fn facet_fseg_page_live_rs(
    fsegs: *mut c_void,
    seg_idx: c_int,
    page: c_int,
    live_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads page live bitmap inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let fs = &mut *fsegs.cast::<FctSeg>().add(seg_idx as usize);
            sift_seg_page_live(fs.seg, &fs.dc, page, live_out);
        })
    }
}

pub(crate) unsafe fn facet_fseg_probe_end_rs(fsegs: *mut c_void, seg_idx: c_int) {
    // SAFETY: releases segment stream reader pins.
    unsafe {
        let fs = &*fsegs.cast::<FctSeg>().add(seg_idx as usize);
        r3_seg_sr_release(&raw mut (*fs.seg).sr);
    }
}

pub(crate) unsafe fn facet_fseg_dict_begin_rs(
    fsegs: *mut c_void,
    nseg: c_int,
    chunkcx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: opens dictionary iterators for all segments inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let fs = fsegs.cast::<FctSeg>();
            for i in 0..(nseg.max(0) as usize) {
                let f = &mut *fs.add(i);
                f.iter = sift_dict_iter((*f.seg).dict.cast(), ptr::null(), 0, chunkcx).cast();
            }
        })
    }
}

pub(crate) unsafe fn facet_fseg_dict_next_rs(
    fsegs: *mut c_void,
    seg_idx: c_int,
    term_out: *mut *const c_char,
    len_out: *mut c_int,
    more_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: advances segment dict iterator inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let fs = &mut *fsegs.cast::<FctSeg>().add(seg_idx as usize);
            let ok = sift_dict_iter_next(
                fs.iter.cast(),
                (&raw mut fs.term).cast(),
                &raw mut fs.len,
                &raw mut fs.info,
            );
            r3_seg_sr_release(&raw mut (*fs.seg).sr);
            *term_out = fs.term;
            *len_out = fs.len;
            *more_out = ok;
        })
    }
}

pub(crate) unsafe fn facet_fseg_term_info_rs(
    fsegs: *mut c_void,
    seg_idx: c_int,
    is_inline_out: *mut bool,
    keys_out: *mut *const u64,
    df_out: *mut u32,
) {
    // SAFETY: reads cached `SiftTermInfo` from `FctSeg`.
    unsafe {
        let fs = &*fsegs.cast::<FctSeg>().add(seg_idx as usize);
        *is_inline_out = (fs.info.flags & SIFT_TERM_INLINE) != 0;
        *keys_out = fs.info.inline_keys.as_ptr();
        *df_out = fs.info.df;
    }
}

pub(crate) unsafe fn facet_fseg_post_open_rs(
    fsegs: *mut c_void,
    seg_idx: c_int,
    tmpcx: *mut c_void,
    cur_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: opens posting cursor for current dict term inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let fs = &mut *fsegs.cast::<FctSeg>().add(seg_idx as usize);
            let pc = sift_post_open((&raw mut (*fs.seg).sr).cast(), &raw const fs.info, tmpcx);
            *cur_out = sift_post_cursor(pc).cast();
        })
    }
}

pub(crate) unsafe fn facet_fseg_post_close_rs(
    fsegs: *mut c_void,
    seg_idx: c_int,
    tmpcx: *mut c_void,
) {
    // SAFETY: releases segment reader and resets scratch context.
    unsafe {
        let fs = &*fsegs.cast::<FctSeg>().add(seg_idx as usize);
        r3_seg_sr_release(&raw mut (*fs.seg).sr);
        r3_host_mcxt_reset(tmpcx);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn facet_reduce_spool_op_rs(
    op: c_int,
    kb: c_int,
    term: *const u8,
    term_len: c_int,
    count: i64,
    state_slot: *mut *mut c_void,
    out_buf: *mut u8,
    out_len: *mut c_int,
    out_count: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: dispatches reduce handoff spool ops directly via `r3_host_spool_*`.
    unsafe {
        if op == 6 {
            return r3_host_spool_budget(kb as usize, state_slot, err);
        }
        if op == 7 {
            let st1 = r3_host_spool_write(
                *state_slot,
                (&raw const count).cast(),
                size_of::<i64>(),
                err,
            );
            if st1 != SiftStatus::Ok {
                return st1;
            }
            let st2 = r3_host_spool_write(
                *state_slot,
                (&raw const term_len).cast(),
                size_of::<c_int>(),
                err,
            );
            if st2 != SiftStatus::Ok {
                return st2;
            }
            return r3_host_spool_write(*state_slot, term.cast(), term_len as usize, err);
        }
        if op == 8 {
            let len = r3_host_spool_len(*state_slot);
            *out_count = len as i64;
            bm25a_facet_stat_inc(20, len);
            return r3_host_spool_rewind(*state_slot, err);
        }
        if op == 9 {
            let mut cnt = 0i64;
            let mut ln: c_int = 0;
            let st1 = r3_host_spool_read(*state_slot, (&raw mut cnt).cast(), size_of::<i64>(), err);
            if st1 != SiftStatus::Ok {
                return st1;
            }
            let st2 =
                r3_host_spool_read(*state_slot, (&raw mut ln).cast(), size_of::<c_int>(), err);
            if st2 != SiftStatus::Ok {
                return st2;
            }
            let st3 = r3_host_spool_read(*state_slot, out_buf.cast(), ln as usize, err);
            if st3 == SiftStatus::Ok {
                *out_count = cnt;
                *out_len = ln;
            }
            return st3;
        }
        if op == 10 && !(*state_slot).is_null() {
            r3_host_spool_close(*state_slot);
            *state_slot = ptr::null_mut();
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn facet_f2_tidbridge_add_rs(
    br: *mut c_void,
    blk: u32,
    offmask: *const u64,
    bytes_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: updates `SiftTidBridge` page mask directly in Rust inside `SIFT_HOST_TRY`.
    unsafe {
        guarded_status(err, || {
            let b = br.cast::<SiftTidBridge>();
            if !offmask.is_null() {
                sift_tidbridge_add_page_mask(b, blk, offmask);
            }
            *bytes_out = sift_tidbridge_bytes(b);
        })
    }
}

pub(crate) unsafe fn facet_f2_tidbridge_probe_rs(
    br: *mut c_void,
    tid: *const u64,
    live: *const u64,
    n: c_int,
    probed_out: *mut u64,
) -> c_int {
    // SAFETY: probes `SiftTidBridge` directly in Rust.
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
