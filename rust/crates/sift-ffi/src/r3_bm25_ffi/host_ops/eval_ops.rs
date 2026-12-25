//! Portable Rust wrappers over `sift_bm25_host_op` for eval, rank, and runs leaves,
//! plus Rust-native `RsWbufMtab` replacing PG `HTAB` for write-buffer term DF maps.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::collections::HashMap;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::io_ops::{host_phase_visit, r3_host_analyzer_cfg_from_index};
use super::{call_op, call_op_ok, r3_host_alloc, r3_host_mcxt_switch, rs_register_drop};
use crate::bm25_engine::SiftAnalyzerConfig;
use crate::bm25_engine::analyze_api::sift_analyzer_create;
use crate::flip1_bm25::posting_tf_api::sift_post_rewind;
use crate::flip1_bm25::{SiftCur, SiftSegEntry};
use crate::r3_bm25_ffi::eval_abi::{CSiftIndexState, CSiftWbufDoc, CWbufTermEnt};
use crate::r3_bm25_ffi::seg_abi::{CItemPointerData, CSiftSegment, SIFT_MAX_TERM_BYTES};

#[repr(C)]
#[derive(Copy, Clone)]
struct CMultiRange {
    sr: *mut c_void,
    off: u64,
    len: u64,
}

/* ---- Rust-native WbufTermEnt table (replaces PG HTAB in r3_eval_mtab_*) ---- */

struct RsWbufMtab {
    map: HashMap<[u8; SIFT_MAX_TERM_BYTES + 1], Box<CWbufTermEnt>>,
}

unsafe extern "C" fn drop_wbuf_mtab(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: allocated by `Box::into_raw` in `r3_eval_mtab_inc`.
        drop(unsafe { Box::from_raw(p.cast::<RsWbufMtab>()) });
    }
}

pub(crate) unsafe fn r3_eval_mtab_count(mtab: *mut c_void) -> c_int {
    if mtab.is_null() {
        return 0;
    }
    // SAFETY: `mtab` is an `RsWbufMtab` owned by the query `MemoryContext`.
    unsafe { (*mtab.cast::<RsWbufMtab>()).map.len() as c_int }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_eval_mtab_inc(
    mtab_slot: *mut *mut c_void,
    mcxt: *mut c_void,
    key: *const u8,
    delta: u32,
    set_mode: bool,
    out_ent: *mut *mut CWbufTermEnt,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if (*mtab_slot).is_null() {
            let raw = Box::into_raw(Box::new(RsWbufMtab {
                map: HashMap::with_capacity(64),
            }))
            .cast::<c_void>();
            rs_register_drop(mcxt, raw, drop_wbuf_mtab);
            *mtab_slot = raw;
        }
        let tab = &mut *(*mtab_slot).cast::<RsWbufMtab>();
        let mut k = [0u8; SIFT_MAX_TERM_BYTES + 1];
        ptr::copy_nonoverlapping(key, k.as_mut_ptr(), SIFT_MAX_TERM_BYTES + 1);
        let ent = tab
            .map
            .entry(k)
            .or_insert_with(|| Box::new(CWbufTermEnt { term: k, df: 0 }));
        if set_mode {
            ent.df = delta;
        } else {
            ent.df += delta;
        }
        if !out_ent.is_null() {
            *out_ent = &raw mut **ent;
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_eval_mtab_dump(
    mtab: *mut c_void,
    out: *mut CWbufTermEnt,
    cap: c_int,
) -> c_int {
    if mtab.is_null() || cap <= 0 {
        return 0;
    }
    let tab = unsafe { &*mtab.cast::<RsWbufMtab>() };
    let mut n = 0usize;
    let lim = cap as usize;
    for ent in tab.map.values() {
        if n >= lim {
            break;
        }
        unsafe { *out.add(n) = **ent };
        n += 1;
    }
    n as c_int
}

/* ---- Eval knobs, dir, state open, prefetch, list, vis, callbacks ---- */

#[inline]
pub(crate) unsafe fn r3_eval_prefix_budget() -> u64 {
    unsafe { call_op_ok(23, 0, |_| {}) }.u[3]
}

#[inline]
pub(crate) unsafe fn r3_eval_max_expansions() -> c_int {
    unsafe { call_op_ok(23, 0, |_| {}) }.i[1] as c_int
}

#[inline]
pub(crate) unsafe fn r3_eval_limit_query_leaves() -> c_int {
    unsafe { call_op_ok(23, 0, |_| {}) }.i[2] as c_int
}

#[inline]
pub(crate) unsafe fn r3_eval_limit_plan_expansions() -> c_int {
    unsafe { call_op_ok(23, 0, |_| {}) }.i[3] as c_int
}

#[inline]
pub(crate) unsafe fn r3_eval_count_gate() {
    let _ = unsafe { call_op_ok(23, 2, |c| c.i[1] = 0) };
}

#[inline]
pub(crate) unsafe fn r3_eval_dir_nsegs(dir: *const c_void) -> c_int {
    unsafe { call_op_ok(36, 0, |c| c.p[0] = dir.cast_mut()) }.i[1] as c_int
}

#[inline]
pub(crate) unsafe fn r3_eval_dir_seg(dir: *const c_void, i: c_int) -> *const SiftSegEntry {
    let base =
        unsafe { call_op_ok(36, 0, |c| c.p[0] = dir.cast_mut()) }.p[1].cast::<SiftSegEntry>();
    unsafe { base.add(i as usize) }
}

#[inline]
pub(crate) unsafe fn r3_eval_dir_bytes(dir: *const c_void) -> usize {
    unsafe { call_op_ok(36, 0, |c| c.p[0] = dir.cast_mut()) }.u[1] as usize
}

#[inline]
pub(crate) unsafe fn r3_eval_dir_read(
    index: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { call_op(36, 1, |c| c.p[0] = index, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[1] };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_eval_dir_k1_b(dir: *const c_void, k1: *mut f32, b: *mut f32) {
    let c = unsafe { call_op_ok(36, 0, |c| c.p[0] = dir.cast_mut()) };
    unsafe {
        *k1 = c.f[0] as f32;
        *b = c.f[1] as f32;
    }
}

#[inline]
pub(crate) unsafe fn r3_eval_index_k1_b(index: *mut c_void, k1: *mut f32, b: *mut f32) {
    let c = unsafe { call_op_ok(36, 2, |c| c.p[0] = index) };
    unsafe {
        *k1 = c.f[0] as f32;
        *b = c.f[1] as f32;
    }
}

#[inline]
pub(crate) unsafe fn r3_eval_query_leaves_err(
    max_leaves: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { call_op(40, 0, |c| c.i[1] = i64::from(max_leaves), err).0 }
}

pub(crate) unsafe fn r3_eval_state_open_dir_raw(
    index: *mut c_void,
    mcxt: *mut c_void,
    dir: *const c_void,
    out: *mut *mut CSiftIndexState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut raw_s: *mut c_void = ptr::null_mut();
        let st = r3_host_alloc(
            mcxt,
            size_of::<CSiftIndexState>(),
            true,
            false,
            &mut raw_s,
            err,
        );
        if st != SiftStatus::Ok {
            return st;
        }
        let old = r3_host_mcxt_switch(mcxt);
        let s = raw_s.cast::<CSiftIndexState>();
        (*s).index = index;
        (*s).mcxt = mcxt;
        let (st, dc) = call_op(
            36,
            1,
            |c| {
                c.p[0] = if dir.is_null() { index } else { dir.cast_mut() };
                c.b[0] = !dir.is_null();
                c.b[1] = dir.is_null();
            },
            err,
        );
        if st != SiftStatus::Ok {
            r3_host_mcxt_switch(old);
            return st;
        }
        (*s).dir = dc.p[1];
        let mut cfg = SiftAnalyzerConfig::zeroed();
        let st = r3_host_analyzer_cfg_from_index(index, &raw mut cfg, err);
        if st != SiftStatus::Ok {
            r3_host_mcxt_switch(old);
            return st;
        }
        let (st, _) = call_op(
            36,
            6,
            |c| {
                c.p[0] = index;
                c.p[1] = (*s).dir;
                c.u[0] = u64::from(cfg.hash);
            },
            err,
        );
        if st != SiftStatus::Ok {
            r3_host_mcxt_switch(old);
            return st;
        }
        (*s).nfields = c_int::from(cfg.nfields);
        (*s).analyzer = sift_analyzer_create(&raw const cfg, mcxt).cast();
        let nsegs = r3_eval_dir_nsegs((*s).dir).max(1) as usize;
        let mut raw_priv: *mut c_void = ptr::null_mut();
        let st = r3_host_alloc(
            mcxt,
            nsegs * size_of::<*mut CSiftSegment>(),
            true,
            false,
            &mut raw_priv,
            err,
        );
        r3_host_mcxt_switch(old);
        if st != SiftStatus::Ok {
            return st;
        }
        (*s).priv_segs = raw_priv.cast();
        *out = s;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_eval_sr_prefetch_multi(
    srs: *const *mut c_void,
    offs: *const u64,
    lens: *const u64,
    n: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if n == 0 {
        return SiftStatus::Ok;
    }
    let mut ranges = Vec::with_capacity(n);
    for i in 0..n {
        unsafe {
            ranges.push(CMultiRange {
                sr: *srs.add(i),
                off: *offs.add(i),
                len: *lens.add(i),
            });
        }
    }
    let mut off = 0usize;
    while off < n {
        let take = (n - off).min(i32::MAX as usize);
        let (st, _) = unsafe {
            call_op(
                32,
                5,
                |c| {
                    c.p[0] = ranges.as_ptr().add(off).cast_mut().cast();
                    c.i[1] = take as i64;
                },
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        off += take;
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn r3_eval_cs_append(
    list_ptr: *mut *mut c_void,
    item: *mut c_void,
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            40,
            1,
            |c| {
                c.p[0] = list_ptr.cast();
                c.p[1] = item;
                c.p[2] = cx;
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_eval_call_next_range(
    cb: unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32) -> bool,
    arg: *mut c_void,
    lo: *mut u32,
    hi: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::host_call_bool(
            41,
            0,
            &[cb as *mut c_void, arg, lo.cast(), hi.cast()],
            &[],
            &[],
            &[],
            out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn r3_eval_vis_sb_mask(
    vis: *mut c_void,
    sb: u32,
    allvis: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::host_call(
            41,
            1,
            &[vis, allvis.cast()],
            &[],
            &[u64::from(sb)],
            &[],
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_eval_vis_filter_page(
    vis: *mut c_void,
    blk: u32,
    offmask: *mut u64,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe {
        super::host_call(
            41,
            2,
            &[vis, offmask.cast()],
            &[],
            &[u64::from(blk)],
            &[],
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out = c.i[1] as c_int };
    }
    st
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_eval_call_verify(
    cb: unsafe extern "C" fn(*mut c_void, *mut CItemPointerData, bool, *mut *mut c_void) -> bool,
    arg: *mut c_void,
    tid: *mut CItemPointerData,
    need_doc: bool,
    doc: *mut *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::host_call_bool(
            41,
            3,
            &[cb as *mut c_void, arg, tid.cast(), doc.cast()],
            &[],
            &[],
            &[false, need_doc],
            out,
            err,
        )
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_eval_call_group_verify(
    cb: unsafe extern "C" fn(
        *mut c_void,
        *mut CItemPointerData,
        bool,
        *mut *mut c_void,
        *mut i64,
        *mut u8,
    ) -> bool,
    arg: *mut c_void,
    tid: *mut CItemPointerData,
    need_doc: bool,
    doc: *mut *mut c_void,
    keys: *mut i64,
    nullmask: *mut u8,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::host_call_bool(
            41,
            4,
            &[
                cb as *mut c_void,
                arg,
                tid.cast(),
                doc.cast(),
                keys.cast(),
                nullmask.cast(),
            ],
            &[],
            &[],
            &[false, need_doc],
            out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn r3_eval_call_page_fn(
    cb: unsafe extern "C" fn(*mut c_void, u32, *const u64),
    arg: *mut c_void,
    blk: u32,
    offmask: *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::host_call(
            41,
            5,
            &[cb as *mut c_void, arg, offmask.cast_mut().cast()],
            &[],
            &[u64::from(blk)],
            &[],
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_eval_call_page_step(
    cb: unsafe extern "C" fn(*mut c_void, u32, *const u64) -> bool,
    arg: *mut c_void,
    blk: u32,
    offmask: *const u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe {
        call_op(
            41,
            6,
            |c| {
                c.p[0] = cb as *mut c_void;
                c.p[1] = arg;
                c.u[0] = u64::from(blk);
                c.p[2] = offmask.cast_mut().cast();
            },
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out = c.b[0] };
    }
    st
}

/* ---- Wbuf bridge (PG calls Rust wread directly; embed returns no-op) ---- */

#[inline]
pub(crate) unsafe fn r3_eval_wbuf_bloom_has(bloom: *const u64, nwords: c_int, hash: u32) -> bool {
    #[cfg(feature = "host-pg")]
    {
        unsafe { crate::r3_bm25_ffi::pg_helpers::wbuf_bloom_has_rs(bloom, nwords, hash) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (bloom, nwords, hash);
        false
    }
}

#[inline]
pub(crate) unsafe fn r3_eval_wbuf_has_field_totals(entry: *const SiftSegEntry) -> bool {
    #[cfg(feature = "host-pg")]
    {
        unsafe { (*entry).format >= 2 }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = entry;
        false
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_eval_wbuf_open(
    index: *mut c_void,
    entry: *const SiftSegEntry,
    mcxt: *mut c_void,
    filter: Option<unsafe extern "C" fn(*mut c_void, *const u64, c_int) -> bool>,
    arg: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    #[cfg(feature = "host-pg")]
    {
        unsafe {
            crate::r3_bm25_ffi::pg_b::wread::wbuf_open_st(index, entry, mcxt, filter, arg, out, err)
        }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (index, entry, mcxt, filter, arg, err);
        unsafe { *out = ptr::null_mut() };
        SiftStatus::Ok
    }
}

#[inline]
pub(crate) unsafe fn r3_eval_wbuf_next(
    r: *mut c_void,
    doc: *mut CSiftWbufDoc,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    #[cfg(feature = "host-pg")]
    {
        unsafe { crate::r3_bm25_ffi::pg_b::wread::wbuf_next_st(r, doc, out, err) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (r, doc, err);
        unsafe { *out = false };
        SiftStatus::Ok
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_eval_wbuf_finish(
    r: *mut c_void,
    note_walked: bool,
    fields: bool,
    fdocs: *mut u64,
    fsum: *mut u64,
    ndocs: *mut u64,
    sum_dl: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    #[cfg(feature = "host-pg")]
    {
        unsafe {
            crate::r3_bm25_ffi::pg_b::wread::wbuf_finish_st(
                r,
                note_walked,
                fields,
                fdocs,
                fsum,
                ndocs,
                sum_dl,
                err,
            )
        }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (r, note_walked, fields, fdocs, fsum, err);
        unsafe {
            if !ndocs.is_null() {
                *ndocs = 0;
            }
            if !sum_dl.is_null() {
                *sum_dl = 0;
            }
        }
        SiftStatus::Ok
    }
}

/* ---- Rank & Runs wrappers ---- */

#[inline]
pub(crate) unsafe fn r3_rank_test_mode() -> c_int {
    unsafe { call_op_ok(23, 1, |_| {}) }.i[4] as c_int
}

#[inline]
pub(crate) unsafe fn r3_rank_work_mem_kb() -> c_int {
    unsafe { call_op_ok(23, 0, |_| {}) }.i[4] as c_int
}

#[inline]
pub(crate) unsafe fn r3_rank_limit_batch_leaves() -> c_int {
    unsafe { call_op_ok(23, 0, |_| {}) }.i[5] as c_int
}

#[inline]
pub(crate) unsafe fn r3_rank_limit_batch_units() -> c_int {
    unsafe { call_op_ok(23, 0, |_| {}) }.i[6] as c_int
}

#[inline]
pub(crate) unsafe fn r3_rank_visit_phase(kind: c_int) {
    unsafe { host_phase_visit(if kind == 0 { 7 } else { 8 }) };
}

#[inline]
pub(crate) unsafe fn r3_rank_budget_check(bytes: usize, err: *mut SiftErrBuf) -> SiftStatus {
    let wm = unsafe { r3_rank_work_mem_kb() };
    unsafe {
        call_op(
            36,
            4,
            |c| {
                c.u[0] = bytes as u64;
                c.i[1] = i64::from(wm);
                c.p[0] = c"a ranked search of the matches".as_ptr().cast_mut().cast();
                c.p[1] = c"work_mem".as_ptr().cast_mut().cast();
                c.p[2] = c"add a LIMIT that the search can take (a filter after the search keeps every match)".as_ptr().cast_mut().cast();
            },
            err,
        )
        .0
    }
}

pub(crate) unsafe fn r3_rank_cur_rewind_list(posting_list: *mut c_void) {
    let c = unsafe { call_op_ok(40, 2, |c| c.p[0] = posting_list) };
    let n = c.i[1].max(0) as usize;
    let elems = c.p[1].cast::<*mut c_void>();
    for i in 0..n {
        // SAFETY: `ListCell` holds a single pointer (`void *ptr_value`).
        unsafe { sift_post_rewind((*elems.add(i)).cast()) };
    }
}

pub(crate) unsafe fn r3_rank_cur_reset_ops(ops_list: *mut c_void) {
    let c = unsafe { call_op_ok(40, 2, |c| c.p[0] = ops_list) };
    let n = c.i[1].max(0) as usize;
    let elems = c.p[1].cast::<*mut c_void>();
    for i in 0..n {
        unsafe {
            let cur = (*elems.add(i)).cast::<SiftCur>();
            (*cur).state = 0;
        }
    }
}

#[inline]
pub(crate) unsafe fn r3_rank_bridge_intersect_pages(
    bsb: *const crate::r3_bm25_ffi::eval_abi::CSiftTidBridgeSB,
    fs_pages: *const u64,
    out: *mut u64,
) -> bool {
    unsafe {
        call_op_ok(40, 3, |c| {
            c.p[0] = bsb.cast_mut().cast();
            c.p[1] = fs_pages.cast_mut().cast();
            c.p[2] = out.cast();
        })
    }
    .b[0]
}

#[inline]
pub(crate) unsafe fn r3_rank_hitspill_begin(
    mcxt: *mut c_void,
    work_mem_kb: c_int,
    ordered: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    #[cfg(feature = "host-pg")]
    {
        unsafe {
            crate::r3_bm25_ffi::pg_cache_api::hitspill_begin_st(
                mcxt,
                work_mem_kb,
                ordered,
                out,
                err,
            )
        }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (mcxt, work_mem_kb, ordered, err);
        unsafe { *out = ptr::null_mut() };
        SiftStatus::Ok
    }
}

#[inline]
pub(crate) unsafe fn r3_rank_hitspill_put(
    s: *mut c_void,
    key: u64,
    root: u64,
    score: f32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    #[cfg(feature = "host-pg")]
    {
        unsafe {
            crate::r3_bm25_ffi::pg_cache_api::hitspill_put_st(s.cast(), key, root, score, err)
        }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (s, key, root, score, err);
        SiftStatus::Ok
    }
}

#[inline]
pub(crate) unsafe fn r3_rank_hitspill_finish(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    #[cfg(feature = "host-pg")]
    {
        unsafe { crate::r3_bm25_ffi::pg_cache_api::hitspill_finish_st(s.cast(), err) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (s, err);
        SiftStatus::Ok
    }
}

#[inline]
pub(crate) unsafe fn r3_rank_hitspill_next_pair(
    s: *mut c_void,
    key: *mut u64,
    root: *mut u64,
    score: *mut f32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    #[cfg(feature = "host-pg")]
    {
        unsafe {
            crate::r3_bm25_ffi::pg_cache_api::hitspill_next_pair_st(
                s.cast(),
                key,
                root,
                score,
                out_ok,
                err,
            )
        }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (s, key, root, score, err);
        unsafe { *out_ok = false };
        SiftStatus::Ok
    }
}

#[inline]
pub(crate) unsafe fn r3_rank_hitspill_end(s: *mut c_void) {
    #[cfg(feature = "host-pg")]
    {
        unsafe { crate::r3_bm25_ffi::pg_cache_api::sift_hitspill_end(s.cast()) };
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = s;
    }
}

#[inline]
pub(crate) unsafe fn r3_runs_test_fanin() -> c_int {
    unsafe { call_op_ok(23, 1, |_| {}) }.i[5] as c_int
}

#[inline]
pub(crate) unsafe fn r3_runs_test_sample_bytes() -> u64 {
    unsafe { call_op_ok(23, 0, |_| {}) }.u[4]
}

#[inline]
pub(crate) unsafe fn r3_runs_limit_resident(cur: usize) -> usize {
    unsafe { call_op_ok(23, 1, |c| c.u[0] = cur as u64) }.u[0] as usize
}

#[inline]
pub(crate) unsafe fn r3_runs_visit_finish() {
    unsafe { host_phase_visit(9) };
}

#[inline]
pub(crate) unsafe fn r3_runs_test_merge_term(
    nterms: u32,
    df: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            23,
            2,
            |c| {
                c.i[1] = 1;
                c.u[0] = u64::from(nterms);
                c.u[1] = df;
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_runs_report_progress(
    cb: unsafe extern "C" fn(u64, u64),
    done: u64,
    total: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            33,
            8,
            |c| {
                c.p[0] = cb as *mut c_void;
                c.u[0] = done;
                c.u[1] = total;
            },
            err,
        )
        .0
    }
}
