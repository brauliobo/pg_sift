use crate::SiftAnalyzerConfig;
use crate::analyze_api::sift_analyzer_create;
use crate::dispatch::io::{bm25_budget_check, host_phase_visit, pg_analyzer_cfg_from_index};
use crate::dispatch::{host_try_out, host_try_void, pg_alloc, pg_mcxt_switch, rs_register_drop};
use crate::eval_abi::{CSiftIndexState, CSiftWbufDoc, CWbufTermEnt};
use crate::posting_tf_api::sift_post_rewind;
use crate::seg_abi::{CItemPointerData, CSiftSegment, SIFT_MAX_TERM_BYTES};
use crate::{SiftCur, SiftSegEntry};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
#[cfg(feature = "host-pg")]
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg_leaf;
use std::collections::HashMap;
#[repr(C)]
#[derive(Copy, Clone)]
struct EvalMultiRange {
    sr: *mut c_void,
    off: u64,
    len: u64,
}
/* ---- Rust-native WbufTermEnt table (replaces PG HTAB in eval_mtab_*) ---- */
pub(crate) struct RsWbufMtab {
    map: HashMap<[u8; SIFT_MAX_TERM_BYTES + 1], Box<CWbufTermEnt>>,
}
unsafe extern "C" fn drop_wbuf_mtab(p: *mut c_void) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p.cast::<RsWbufMtab>()) });
    }
}
pub(crate) unsafe fn eval_mtab_count(mtab: *mut RsWbufMtab) -> c_int {
    if mtab.is_null() {
        return 0;
    }
    unsafe { (*mtab).map.len() as c_int }
}
pub(crate) unsafe fn eval_mtab_inc(
    mtab_slot: *mut *mut RsWbufMtab,
    mcxt: *mut HostMemCtx,
    key: *const u8,
    delta: u32,
    set_mode: bool,
    out_ent: *mut *mut CWbufTermEnt,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if (*mtab_slot).is_null() {
            let raw = Box::into_raw(Box::new(RsWbufMtab {
                map: HashMap::with_capacity(64),
            }))
            .cast();
            rs_register_drop(mcxt, raw, drop_wbuf_mtab);
            *mtab_slot = raw.cast();
        }
        let tab = &mut **mtab_slot;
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
pub(crate) unsafe fn eval_mtab_dump(
    mtab: *mut RsWbufMtab,
    out: *mut CWbufTermEnt,
    cap: c_int,
) -> c_int {
    unsafe {
        if mtab.is_null() || cap <= 0 {
            return 0;
        }
        let tab = &*mtab.cast::<RsWbufMtab>();
        let (mut n, lim) = (0usize, cap as usize);
        for ent in tab.map.values() {
            if n >= lim {
                break;
            }
            *out.add(n) = **ent;
            n += 1;
        }
        n as c_int
    }
}
/* ---- Eval knobs, dir, state open, prefetch, list, vis, callbacks ---- */
#[inline]
pub(crate) fn eval_prefix_budget() -> u64 {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 0).run() }.u3
}
#[inline]
pub(crate) fn eval_max_expansions() -> c_int {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 0).run() }.i1 as c_int
}
#[inline]
pub(crate) fn eval_limit_query_leaves() -> c_int {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 0).run() }.i2 as c_int
}
#[inline]
pub(crate) fn eval_limit_plan_expansions() -> c_int {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 0).run() }.i3 as c_int
}
#[inline]
pub(crate) unsafe fn eval_count_gate(err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 2, i1: 0).call(err) }
}
#[inline]
pub(crate) unsafe fn eval_dir_nsegs(dir: *const c_void) -> c_int {
    unsafe { pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: dir.cast_mut()).run() }.i1 as c_int
}
#[inline]
pub(crate) unsafe fn eval_dir_seg(dir: *const c_void, i: c_int) -> *const SiftSegEntry {
    let base = unsafe { pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: dir.cast_mut()).run() }
        .p1
        .cast::<SiftSegEntry>();
    unsafe { base.add(i as usize) }
}
#[inline]
pub(crate) unsafe fn eval_dir_bytes(dir: *const c_void) -> usize {
    unsafe { pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: dir.cast_mut()).run() }.u1 as usize
}
#[cfg(not(feature = "host-pg"))]
unsafe extern "C" {
    #[link_name = "sift_dir_read"]
    fn embed_dir_read(index: *mut HostRel) -> *mut c_void;
    #[link_name = "sift_dir_copy"]
    fn embed_dir_copy(snap: *const sift_abi::HostSnap) -> *mut c_void;
    #[link_name = "sift_dir_read_memo"]
    fn embed_dir_read_memo(index: *mut HostRel) -> *mut c_void;
    #[link_name = "sift_sr_prefetch_multi"]
    fn embed_sr_prefetch_multi(ranges: *const EvalMultiRange, n: c_int) -> u64;
    #[link_name = "sift_vis_sb_mask"]
    fn embed_vis_sb_mask(vis: *mut c_void, sb: u32, allvis: *mut u64);
    #[link_name = "sift_vis_filter_page"]
    fn embed_vis_filter_page(vis: *mut c_void, blk: u32, offmask: *mut u64) -> c_int;
}
#[inline]
pub(crate) unsafe fn eval_dir_read(
    index: *mut HostRel,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out, err, || {
            #[cfg(feature = "host-pg")]
            {
                crate::bm25::sift_dir_read(index).cast()
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_dir_read(index)
            }
        })
    }
}
#[inline]
pub(crate) unsafe fn eval_dir_k1_b(dir: *const c_void, k1: *mut f32, b: *mut f32) {
    let c = unsafe { pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: dir.cast_mut()).run() };
    unsafe {
        *k1 = c.f0 as f32;
        *b = c.f1 as f32;
    }
}
#[inline]
pub(crate) unsafe fn eval_index_k1_b(index: *mut HostRel, k1: *mut f32, b: *mut f32) {
    let c = unsafe { pg_leaf!(crate::dispatch::Bm25Directory; i0: 2, p0: index).run() };
    unsafe {
        *k1 = c.f0 as f32;
        *b = c.f1 as f32;
    }
}
#[inline]
pub(crate) unsafe fn eval_query_leaves_err(max_leaves: c_int, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { pg_leaf!(crate::dispatch::Bm25Query; i0: 0, i1: i64::from(max_leaves)).call(err) }
}
pub(crate) unsafe fn eval_state_open_dir_raw(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    dir: *const c_void,
    out: *mut *mut CSiftIndexState,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut raw_s = ptr::null_mut();
        crate::try_status!(pg_alloc(
            mcxt,
            size_of::<CSiftIndexState>(),
            true,
            false,
            &mut raw_s,
            err,
        ));
        let old = pg_mcxt_switch(mcxt);
        let s = raw_s.cast::<CSiftIndexState>();
        (*s).index = index;
        (*s).mcxt = mcxt;
        let mut dir_ptr = ptr::null_mut();
        let st = host_try_out(&raw mut dir_ptr, err, || {
            #[cfg(feature = "host-pg")]
            if !dir.is_null() {
                crate::bm25::sift_dir_copy(dir.cast()).cast()
            } else {
                crate::bm25::sift_dir_read_memo(index)
            }
            #[cfg(not(feature = "host-pg"))]
            if !dir.is_null() {
                embed_dir_copy(dir.cast())
            } else {
                embed_dir_read_memo(index)
            }
        });
        if st != SiftStatus::Ok {
            pg_mcxt_switch(old);
            return st;
        }
        (*s).dir = dir_ptr.cast();
        let mut cfg = SiftAnalyzerConfig::default();
        let st = pg_analyzer_cfg_from_index(index, &raw mut cfg, err);
        if st != SiftStatus::Ok {
            pg_mcxt_switch(old);
            return st;
        }
        let (st, _) = pg_leaf!(crate::dispatch::Bm25Directory; i0: 6, p0: index, p1: (*s).dir, u0: u64::from(cfg.hash))
        .with_status(err);
        if st != SiftStatus::Ok {
            pg_mcxt_switch(old);
            return st;
        }
        (*s).nfields = c_int::from(cfg.nfields);
        (*s).analyzer = sift_analyzer_create(&raw const cfg, mcxt).cast();
        let nsegs = eval_dir_nsegs((*s).dir).max(1) as usize;
        let mut raw_priv = ptr::null_mut();
        let st = pg_alloc(
            mcxt,
            nsegs * size_of::<*mut CSiftSegment>(),
            true,
            false,
            &mut raw_priv,
            err,
        );
        pg_mcxt_switch(old);
        sift_pg_base::try_status!(st);
        (*s).priv_segs = raw_priv.cast();
        *out = s;
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn eval_sr_prefetch_multi(
    srs: *const *mut c_void,
    offs: *const u64,
    lens: *const u64,
    n: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if n == 0 {
            return SiftStatus::Ok;
        }
        let mut ranges = Vec::with_capacity(n);
        for i in 0..n {
            ranges.push(EvalMultiRange {
                sr: *srs.add(i),
                off: *offs.add(i),
                len: *lens.add(i),
            });
        }
        let mut off = 0usize;
        while off < n {
            let take = (n - off).min(i32::MAX as usize) as c_int;
            let ptr = ranges.as_ptr().add(off);
            crate::try_status!(host_try_void(err, || {
                #[cfg(feature = "host-pg")]
                {
                    let _ = crate::bm25::sift_sr_prefetch_multi(ptr.cast(), take);
                }
                #[cfg(not(feature = "host-pg"))]
                {
                    let _ = embed_sr_prefetch_multi(ptr, take);
                }
            }));
            off += take as usize;
        }
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) unsafe fn eval_cs_append(
    list_ptr: *mut *mut sift_abi::PgList,
    item: *mut c_void,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_leaf!(crate::dispatch::Bm25Query; i0: 1, p0: list_ptr, p1: item, p2: cx)
            .with_status(err)
            .0
    }
}
#[inline]
pub(crate) unsafe fn eval_call_next_range(
    cb: unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32) -> bool,
    arg: *mut c_void,
    lo: *mut u32,
    hi: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_out(out, err, || cb(arg, lo, hi)) }
}
#[inline]
pub(crate) unsafe fn eval_vis_sb_mask(
    vis: *mut c_void,
    sb: u32,
    allvis: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::bm25::sift_vis_sb_mask(vis.cast(), sb, allvis);
            #[cfg(not(feature = "host-pg"))]
            embed_vis_sb_mask(vis, sb, allvis);
        })
    }
}
#[inline]
pub(crate) unsafe fn eval_vis_filter_page(
    vis: *mut c_void,
    blk: u32,
    offmask: *mut u64,
    out: *mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out, err, || {
            #[cfg(feature = "host-pg")]
            {
                crate::bm25::sift_vis_filter_page(vis.cast(), blk, offmask)
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_vis_filter_page(vis, blk, offmask)
            }
        })
    }
}
#[inline]
pub(crate) unsafe fn eval_call_verify(
    cb: unsafe extern "C" fn(
        *mut c_void,
        *mut CItemPointerData,
        bool,
        *mut *mut sift_abi::handles::Varlena,
    ) -> bool,
    arg: *mut c_void,
    tid: *mut CItemPointerData,
    need_doc: bool,
    doc: *mut *mut sift_abi::handles::Varlena,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_out(out, err, || cb(arg, tid, need_doc, doc)) }
}
pub(crate) struct EvalCallGroupVerifyArgs<'a0> {
    pub(crate) cb: unsafe extern "C" fn(
        *mut c_void,
        *mut CItemPointerData,
        bool,
        *mut *mut sift_abi::handles::Varlena,
        *mut i64,
        *mut u8,
    ) -> bool,
    pub(crate) arg: *mut c_void,
    pub(crate) tid: *mut CItemPointerData,
    pub(crate) need_doc: bool,
    pub(crate) doc: *mut *mut sift_abi::handles::Varlena,
    pub(crate) keys: *mut i64,
    pub(crate) nullmask: *mut u8,
    pub(crate) out: *mut bool,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn eval_call_group_verify(
    EvalCallGroupVerifyArgs {
        cb,
        arg,
        tid,
        need_doc,
        doc,
        keys,
        nullmask,
        out,
        err,
    }: EvalCallGroupVerifyArgs<'_>,
) -> SiftStatus {
    unsafe { host_try_out(out, err, || cb(arg, tid, need_doc, doc, keys, nullmask)) }
}
#[inline]
pub(crate) unsafe fn eval_call_page_fn(
    cb: unsafe extern "C" fn(*mut c_void, u32, *const u64),
    arg: *mut c_void,
    blk: u32,
    offmask: *const u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_void(err, || cb(arg, blk, offmask)) }
}
#[inline]
pub(crate) unsafe fn eval_call_page_step(
    cb: unsafe extern "C" fn(*mut c_void, u32, *const u64) -> bool,
    arg: *mut c_void,
    blk: u32,
    offmask: *const u64,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_out(out, err, || cb(arg, blk, offmask)) }
}
/* ---- Wbuf bridge (PG calls Rust wread directly; embed returns no-op) ---- */
#[inline]
pub(crate) unsafe fn eval_wbuf_bloom_has(bloom: *const u64, nwords: c_int, hash: u32) -> bool {
    #[cfg(feature = "host-pg")]
    {
        unsafe {
            crate::entry::helpers::wbuf_bloom_has_rs(opt_slice(bloom, nwords.max(0) as usize), hash)
        }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (bloom, nwords, hash);
        false
    }
}
#[inline]
pub(crate) unsafe fn eval_wbuf_has_field_totals(entry: *const SiftSegEntry) -> bool {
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
pub(crate) unsafe fn eval_wbuf_open(
    index: *mut HostRel,
    entry: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
    filter: Option<unsafe extern "C" fn(*mut c_void, *const u64, c_int) -> bool>,
    arg: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        #[cfg(feature = "host-pg")]
        {
            crate::guard::run_ffi(err, || {
                crate::planner_maintenance::wread::wbuf_open_st(
                    index, entry, mcxt, filter, arg, out,
                )
            })
        }
        #[cfg(not(feature = "host-pg"))]
        {
            let _ = (index, entry, mcxt, filter, arg, err);
            *out = ptr::null_mut();
            SiftStatus::Ok
        }
    }
}
#[inline]
pub(crate) unsafe fn eval_wbuf_next(
    r: *mut c_void,
    doc: *mut CSiftWbufDoc,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        #[cfg(feature = "host-pg")]
        {
            crate::guard::run_ffi(err, || {
                crate::planner_maintenance::wread::wbuf_next_st(r.cast(), &mut *doc, out)
            })
        }
        #[cfg(not(feature = "host-pg"))]
        {
            let _ = (r, doc, err);
            *out = false;
            SiftStatus::Ok
        }
    }
}
pub(crate) struct EvalWbufFinishArgs {
    pub(crate) r: *mut c_void,
    pub(crate) note_walked: bool,
    pub(crate) fields: bool,
    pub(crate) fdocs: *mut u64,
    pub(crate) fsum: *mut u64,
    pub(crate) ndocs: *mut u64,
    pub(crate) sum_dl: *mut u64,
    pub(crate) err: *mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn eval_wbuf_finish(
    EvalWbufFinishArgs {
        r,
        note_walked,
        fields,
        fdocs,
        fsum,
        ndocs,
        sum_dl,
        err,
    }: EvalWbufFinishArgs,
) -> SiftStatus {
    unsafe {
        #[cfg(feature = "host-pg")]
        {
            crate::guard::run_ffi(err, || {
                crate::planner_maintenance::wread::wbuf_finish_st(
                    r.cast(),
                    note_walked,
                    fields,
                    fdocs,
                    fsum,
                    ndocs,
                    sum_dl,
                )
            })
        }
        #[cfg(not(feature = "host-pg"))]
        {
            let _ = (r, note_walked, fields, fdocs, fsum, err);
            sift_pg_base::guard::write_opt(ndocs, 0);
            sift_pg_base::guard::write_opt(sum_dl, 0);
            SiftStatus::Ok
        }
    }
}
/* ---- Rank & Runs wrappers ---- */
#[inline]
pub(crate) fn rank_test_mode() -> c_int {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 1).run() }.i4 as c_int
}
#[inline]
pub(crate) fn rank_work_mem_kb() -> c_int {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 0).run() }.i4 as c_int
}
#[inline]
pub(crate) fn rank_limit_batch_leaves() -> c_int {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 0).run() }.i5 as c_int
}
#[inline]
pub(crate) fn rank_limit_batch_units() -> c_int {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 0).run() }.i6 as c_int
}
#[inline]
pub(crate) fn rank_visit_phase(kind: c_int) {
    host_phase_visit(if kind == 0 { 7 } else { 8 });
}
#[inline]
pub(crate) unsafe fn rank_budget_check(bytes: usize, err: *mut SiftErrBuf) -> SiftStatus {
    let wm = rank_work_mem_kb();
    unsafe {
        host_try_void(err, || {
            bm25_budget_check(
                bytes,
                wm,
                c"a ranked search of the matches".as_ptr(),
                c"work_mem".as_ptr(),
                c"add a LIMIT that the search can take (a filter after the search keeps every match)".as_ptr(),
            );
        })
    }
}
pub(crate) unsafe fn rank_cur_rewind_list(posting_list: *mut sift_abi::PgList) {
    let c = unsafe { pg_leaf!(crate::dispatch::Bm25Query; i0: 2, p0: posting_list).run() };
    let n = c.i1.max(0) as usize;
    let elems = c.p1.cast::<*mut c_void>();
    for i in 0..n {
        unsafe { sift_post_rewind((*elems.add(i)).cast()) };
    }
}
pub(crate) unsafe fn rank_cur_reset_ops(ops_list: *mut c_void) {
    let c = unsafe { pg_leaf!(crate::dispatch::Bm25Query; i0: 2, p0: ops_list).run() };
    let n = c.i1.max(0) as usize;
    let elems = c.p1.cast::<*mut c_void>();
    for i in 0..n {
        unsafe {
            let cur = (*elems.add(i)).cast::<SiftCur>();
            (*cur).state = 0;
        }
    }
}
#[inline]
pub(crate) unsafe fn rank_bridge_intersect_pages(
    bsb: *const crate::eval_abi::CSiftTidBridgeSB,
    fs_pages: *const u64,
    out: *mut u64,
) -> bool {
    unsafe {
        pg_leaf!(crate::dispatch::Bm25Query; i0: 3, p0: bsb.cast_mut(), p1: fs_pages.cast_mut(), p2: out)
        .run()
    }
    .b0
}
#[inline]
pub(crate) unsafe fn rank_hitspill_begin(
    mcxt: *mut HostMemCtx,
    work_mem_kb: c_int,
    ordered: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    #[cfg(feature = "host-pg")]
    {
        unsafe { crate::entry::cache_api::hitspill_begin_st(mcxt, work_mem_kb, ordered, out, err) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (mcxt, work_mem_kb, ordered, err);
        unsafe { *out = ptr::null_mut() };
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) unsafe fn rank_hitspill_put(
    s: *mut c_void,
    key: u64,
    root: u64,
    score: f32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    #[cfg(feature = "host-pg")]
    {
        unsafe { crate::entry::cache_api::hitspill_put_st(s.cast(), key, root, score, err) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (s, key, root, score, err);
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) unsafe fn rank_hitspill_finish(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    #[cfg(feature = "host-pg")]
    {
        unsafe { crate::entry::cache_api::hitspill_finish_st(s.cast(), err) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (s, err);
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) unsafe fn rank_hitspill_next_pair(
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
            crate::entry::cache_api::hitspill_next_pair_st(s.cast(), key, root, score, out_ok, err)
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
pub(crate) unsafe fn rank_hitspill_end(s: *mut c_void) {
    #[cfg(feature = "host-pg")]
    {
        unsafe { crate::entry::cache_api::sift_hitspill_end(s.cast()) };
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = s;
    }
}
#[inline]
pub(crate) fn runs_test_fanin() -> c_int {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 1).run() }.i5 as c_int
}
#[inline]
pub(crate) fn runs_test_sample_bytes() -> u64 {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 0).run() }.u4
}
#[inline]
pub(crate) fn runs_limit_resident(cur: usize) -> usize {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 1, u0: cur as u64).run() }.u0 as usize
}
#[inline]
pub(crate) fn runs_visit_finish() {
    host_phase_visit(9);
}
#[inline]
pub(crate) unsafe fn runs_test_merge_term(
    nterms: u32,
    df: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_leaf!(crate::dispatch::Bm25Limits; i0: 2, i1: 1, u0: u64::from(nterms), u1: df)
            .with_status(err)
            .0
    }
}
#[inline]
pub(crate) unsafe fn runs_report_progress(
    cb: unsafe extern "C" fn(u64, u64),
    done: u64,
    total: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_void(err, || cb(done, total)) }
}
