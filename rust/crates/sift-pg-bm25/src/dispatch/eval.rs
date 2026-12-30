use crate::SiftAnalyzerConfig;
use crate::analyze_api::sift_analyzer_create;
use crate::dispatch::io::{bm25_budget_check, host_phase_visit, pg_analyzer_cfg_from_index};
use crate::dispatch::{host_try, rs_register_drop};
use crate::eval_abi::{CSiftIndexState, CSiftWbufDoc, CWbufTermEnt};
use crate::host::pg_alloc_res;
use crate::posting_tf_api::sift_post_rewind;
use crate::seg_abi::{CItemPointerData, CSiftSegment, SIFT_MAX_TERM_BYTES};
use crate::{SiftCur, SiftSegEntry};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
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
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<RsWbufMtab>()) };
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
) -> *mut CWbufTermEnt {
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
        sift_pg_base::guard::copy_opt(key, k.as_mut_ptr(), SIFT_MAX_TERM_BYTES + 1);
        let ent = tab
            .map
            .entry(k)
            .or_insert_with(|| Box::new(CWbufTermEnt { term: k, df: 0 }));
        if set_mode {
            ent.df = delta;
        } else {
            ent.df += delta;
        }
        &raw mut **ent
    }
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
macro_rules! eval_limits {
    ($($name:ident => ($sub:expr, $field:ident, $ty:ty)),* $(,)?) => {
        $(#[inline] pub(crate) fn $name() -> $ty {
            unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: $sub).run() }.$field as $ty
        })*
    };
}
eval_limits! {
    eval_prefix_budget => (0, u3, u64),
    eval_max_expansions => (0, i1, c_int),
    eval_limit_query_leaves => (0, i2, c_int),
    eval_limit_plan_expansions => (0, i3, c_int),
    rank_test_mode => (1, i4, c_int),
    rank_work_mem_kb => (0, i4, c_int),
    rank_limit_batch_leaves => (0, i5, c_int),
    rank_limit_batch_units => (0, i6, c_int),
    runs_test_fanin => (1, i5, c_int),
    runs_test_sample_bytes => (0, u4, u64),
}
#[inline]
pub(crate) unsafe fn eval_count_gate() -> Result<(), SiftError> {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 2, i1: 0).try_call() }
}
#[inline]
pub(crate) unsafe fn eval_dir_nsegs(dir: *const c_void) -> c_int {
    #[cfg(feature = "host-pg")]
    {
        unsafe { (*dir.cast::<sift_pg_base::abi::engine::CSiftDirSnapshot>()).nsegs }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        unsafe { pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: dir.cast_mut()).run() }.i1
            as c_int
    }
}
#[inline]
pub(crate) unsafe fn eval_dir_seg(dir: *const c_void, i: c_int) -> *const SiftSegEntry {
    #[cfg(feature = "host-pg")]
    {
        unsafe {
            (*dir.cast::<sift_pg_base::abi::engine::CSiftDirSnapshot>())
                .segs_ptr()
                .cast::<SiftSegEntry>()
                .add(i as usize)
        }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let base =
            unsafe { pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: dir.cast_mut()).run() }
                .p1
                .cast::<SiftSegEntry>();
        unsafe { base.add(i as usize) }
    }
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
pub(crate) unsafe fn eval_dir_read(index: *mut HostRel) -> Result<*mut c_void, SiftError> {
    unsafe {
        host_try(|| {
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
pub(crate) unsafe fn eval_query_leaves_err(max_leaves: c_int) -> Result<(), SiftError> {
    unsafe { pg_leaf!(crate::dispatch::Bm25Query; i0: 0, i1: i64::from(max_leaves)).try_call() }
}
pub(crate) unsafe fn eval_state_open_dir_raw(
    index: *mut HostRel,
    mcxt: *mut HostMemCtx,
    dir: *const c_void,
) -> Result<*mut CSiftIndexState, SiftError> {
    unsafe {
        let s = pg_alloc_res::<CSiftIndexState>(mcxt, size_of::<CSiftIndexState>(), true, false)?;
        let _mcxt = crate::dispatch::PgMcxtGuard::switch(mcxt);
        (*s).index = index;
        (*s).mcxt = mcxt;
        let dir_ptr = host_try(|| {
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
        })?;
        (*s).dir = dir_ptr.cast();
        let mut cfg = SiftAnalyzerConfig::default();
        pg_analyzer_cfg_from_index(index, &raw mut cfg)?;
        pg_leaf!(crate::dispatch::Bm25Directory; i0: 6, p0: index, p1: (*s).dir, u0: u64::from(cfg.hash))
            .try_call()?;
        (*s).nfields = c_int::from(cfg.nfields);
        (*s).analyzer = sift_analyzer_create(&raw const cfg, mcxt).cast();
        let nsegs = eval_dir_nsegs((*s).dir).max(1) as usize;
        (*s).priv_segs = pg_alloc_res::<*mut CSiftSegment>(
            mcxt,
            nsegs * size_of::<*mut CSiftSegment>(),
            true,
            false,
        )?;
        Ok(s)
    }
}
pub(crate) unsafe fn eval_sr_prefetch_multi(
    srs: *const *mut c_void,
    offs: *const u64,
    lens: *const u64,
    n: usize,
) -> Result<(), SiftError> {
    unsafe {
        if n == 0 {
            return Ok(());
        }
        let mut ranges = Vec::with_capacity(n);
        for i in 0..n {
            ranges.push(EvalMultiRange {
                sr: *srs.add(i),
                off: *offs.add(i),
                len: *lens.add(i),
            });
        }
        for chunk in ranges.chunks(i32::MAX as usize) {
            let ptr = chunk.as_ptr();
            let take = chunk.len() as c_int;
            host_try(|| {
                #[cfg(feature = "host-pg")]
                {
                    let _ = crate::bm25::sift_sr_prefetch_multi(ptr.cast(), take);
                }
                #[cfg(not(feature = "host-pg"))]
                {
                    let _ = embed_sr_prefetch_multi(ptr, take);
                }
            })?;
        }
        Ok(())
    }
}
#[inline]
pub(crate) unsafe fn eval_cs_append(
    list_ptr: *mut *mut sift_abi::PgList,
    item: *mut c_void,
    cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        pg_leaf!(crate::dispatch::Bm25Query; i0: 1, p0: list_ptr, p1: item, p2: cx).try_call()
    }
}
#[inline]
pub(crate) unsafe fn eval_call_next_range(
    cb: unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32) -> bool,
    arg: *mut c_void,
    lo: *mut u32,
    hi: *mut u32,
) -> Result<bool, SiftError> {
    unsafe { host_try(|| cb(arg, lo, hi)) }
}
#[inline]
pub(crate) unsafe fn eval_vis_sb_mask(
    vis: *mut c_void,
    sb: u32,
    allvis: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        host_try(|| {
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
) -> Result<c_int, SiftError> {
    unsafe {
        host_try(|| {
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
) -> Result<bool, SiftError> {
    unsafe { host_try(|| cb(arg, tid, need_doc, doc)) }
}
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn eval_call_group_verify(
    cb: unsafe extern "C" fn(
        *mut c_void,
        *mut CItemPointerData,
        bool,
        *mut *mut sift_abi::handles::Varlena,
        *mut i64,
        *mut u8,
    ) -> bool,
    arg: *mut c_void,
    tid: *mut CItemPointerData,
    need_doc: bool,
    doc: *mut *mut sift_abi::handles::Varlena,
    keys: *mut i64,
    nullmask: *mut u8,
) -> Result<bool, SiftError> {
    unsafe { host_try(|| cb(arg, tid, need_doc, doc, keys, nullmask)) }
}
#[inline]
pub(crate) unsafe fn eval_call_page_fn(
    cb: unsafe extern "C" fn(*mut c_void, u32, *const u64),
    arg: *mut c_void,
    blk: u32,
    offmask: *const u64,
) -> Result<(), SiftError> {
    unsafe { host_try(|| cb(arg, blk, offmask)) }
}
#[inline]
pub(crate) unsafe fn eval_call_page_step(
    cb: unsafe extern "C" fn(*mut c_void, u32, *const u64) -> bool,
    arg: *mut c_void,
    blk: u32,
    offmask: *const u64,
) -> Result<bool, SiftError> {
    unsafe { host_try(|| cb(arg, blk, offmask)) }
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
    need_pos: bool,
) -> Result<*mut c_void, SiftError> {
    #[cfg(feature = "host-pg")]
    unsafe {
        let mut out = ptr::null_mut();
        crate::planner_maintenance::wread::wbuf_open_st(
            index, entry, mcxt, filter, arg, need_pos, &mut out,
        )?;
        Ok(out)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (index, entry, mcxt, filter, arg, need_pos);
        Ok(ptr::null_mut())
    }
}
#[inline]
pub(crate) unsafe fn eval_wbuf_next(
    r: *mut c_void,
    doc: *mut CSiftWbufDoc,
) -> Result<bool, SiftError> {
    #[cfg(feature = "host-pg")]
    unsafe {
        let mut out = false;
        crate::planner_maintenance::wread::wbuf_next_st(r.cast(), &mut *doc, &mut out)?;
        Ok(out)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (r, doc);
        Ok(false)
    }
}
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn eval_wbuf_finish(
    r: *mut c_void,
    note_walked: bool,
    fields: bool,
    fdocs: *mut u64,
    fsum: *mut u64,
    ndocs: *mut u64,
    sum_dl: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        #[cfg(feature = "host-pg")]
        {
            crate::planner_maintenance::wread::wbuf_finish_st(
                r.cast(),
                note_walked,
                fields,
                fdocs,
                fsum,
                ndocs,
                sum_dl,
            )
        }
        #[cfg(not(feature = "host-pg"))]
        {
            let _ = (r, note_walked, fields, fdocs, fsum);
            sift_pg_base::guard::write_opt(ndocs, 0);
            sift_pg_base::guard::write_opt(sum_dl, 0);
            Ok(())
        }
    }
}
/* ---- Rank & Runs wrappers ---- */
#[inline]
pub(crate) fn rank_visit_phase(kind: c_int) {
    host_phase_visit(if kind == 0 { 7 } else { 8 });
}
#[inline]
pub(crate) unsafe fn rank_budget_check(bytes: usize) -> Result<(), SiftError> {
    let wm = rank_work_mem_kb();
    unsafe {
        host_try(|| {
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
) -> Result<*mut c_void, SiftError> {
    #[cfg(feature = "host-pg")]
    {
        sift_pg_base::guard::host_out(ptr::null_mut(), |out, eb| unsafe {
            crate::entry::cache_api::hitspill_begin_st(mcxt, work_mem_kb, ordered, out, eb)
        })
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (mcxt, work_mem_kb, ordered);
        Ok(ptr::null_mut())
    }
}
#[inline]
pub(crate) unsafe fn rank_hitspill_put(
    s: *mut c_void,
    key: u64,
    root: u64,
    score: f32,
) -> Result<(), SiftError> {
    #[cfg(feature = "host-pg")]
    {
        sift_pg_base::guard::call_host(|eb| unsafe {
            crate::entry::cache_api::hitspill_put_st(s.cast(), key, root, score, eb)
        })
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (s, key, root, score);
        Ok(())
    }
}
#[inline]
pub(crate) unsafe fn rank_hitspill_finish(s: *mut c_void) -> Result<(), SiftError> {
    #[cfg(feature = "host-pg")]
    {
        sift_pg_base::guard::call_host(|eb| unsafe {
            crate::entry::cache_api::hitspill_finish_st(s.cast(), eb)
        })
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = s;
        Ok(())
    }
}
#[inline]
pub(crate) unsafe fn rank_hitspill_next_pair(
    s: *mut c_void,
    key: *mut u64,
    root: *mut u64,
    score: *mut f32,
) -> Result<bool, SiftError> {
    #[cfg(feature = "host-pg")]
    {
        sift_pg_base::guard::host_out(false, |out_ok, eb| unsafe {
            crate::entry::cache_api::hitspill_next_pair_st(s.cast(), key, root, score, out_ok, eb)
        })
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (s, key, root, score);
        Ok(false)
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
pub(crate) fn runs_limit_resident(cur: usize) -> usize {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 1, u0: cur as u64).run() }.u0 as usize
}
#[inline]
pub(crate) fn runs_visit_finish() {
    host_phase_visit(9);
}
#[inline]
pub(crate) unsafe fn runs_test_merge_term(nterms: u32, df: u64) -> Result<(), SiftError> {
    unsafe {
        pg_leaf!(crate::dispatch::Bm25Limits; i0: 2, i1: 1, u0: u64::from(nterms), u1: df)
            .try_call()
    }
}
#[inline]
pub(crate) unsafe fn runs_report_progress(
    cb: unsafe extern "C" fn(u64, u64),
    done: u64,
    total: u64,
) -> Result<(), SiftError> {
    unsafe { host_try(|| cb(done, total)) }
}
