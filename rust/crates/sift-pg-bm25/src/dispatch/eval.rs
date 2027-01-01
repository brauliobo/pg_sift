use crate::analyze::RsAnalyzer;
use crate::analyze_api::analyzer_in;
use crate::dispatch::io::{bm25_budget_check, host_phase_visit};
use crate::dispatch::live::index_analyzer_config;
use crate::dispatch::{host_try, rs_register_drop};
use crate::eval_abi::{CSiftIndexState, CWbufTermEnt};
use crate::host::alloc_typed;
use crate::host::unwrap_or_raise;
use crate::posting_tf_api::sift_post_rewind;
use crate::seg_abi::{CItemPointerData, SIFT_MAX_TERM_BYTES};
use crate::{SiftCur, SiftSegEntry};
use core::ffi::{c_int, c_void};
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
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
    mcxt: Option<&HostMemCtx>,
    key: *const u8,
    delta: u32,
    set_mode: bool,
) -> *mut CWbufTermEnt {
    unsafe {
        if (*mtab_slot).is_null() {
            let raw = Box::into_raw(Box::new(RsWbufMtab { map: HashMap::with_capacity(64) })).cast();
            rs_register_drop(crate::host::context_ptr(mcxt), raw, drop_wbuf_mtab);
            *mtab_slot = raw.cast();
        }
        let tab = &mut **mtab_slot;
        let mut k = [0u8; SIFT_MAX_TERM_BYTES + 1];
        sift_pg_base::guard::copy_opt(key, k.as_mut_ptr(), SIFT_MAX_TERM_BYTES + 1);
        let ent = tab.map.entry(k).or_insert_with(|| Box::new(CWbufTermEnt { term: k, df: 0 }));
        if set_mode {
            ent.df = delta;
        } else {
            ent.df += delta;
        }
        &raw mut **ent
    }
}
pub(crate) unsafe fn eval_mtab_dump(mtab: *mut RsWbufMtab, out: *mut CWbufTermEnt, cap: c_int) -> c_int {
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
            unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Limits; i0: $sub).try_run()) }.$field as $ty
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
        unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: dir.cast_mut()).try_run()) }.i1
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
            unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: dir.cast_mut()).try_run()) }
                .p1
                .cast::<SiftSegEntry>();
        unsafe { base.add(i as usize) }
    }
}
#[inline]
pub(crate) unsafe fn eval_dir_bytes(dir: *const c_void) -> usize {
    unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: dir.cast_mut()).try_run()) }.u1
        as usize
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
pub(crate) unsafe fn eval_dir_read(index: &HostRel) -> Result<*mut c_void, SiftError> {
    unsafe {
        host_try(|| {
            #[cfg(feature = "host-pg")]
            {
                crate::bm25::sift_dir_read(index.as_ptr()).cast()
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_dir_read(index.as_ptr())
            }
        })
    }
}
#[inline]
pub(crate) unsafe fn eval_dir_k1_b(dir: *const c_void, k1: *mut f32, b: *mut f32) {
    let c = unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: dir.cast_mut()).try_run()) };
    unsafe {
        *k1 = c.f0 as f32;
        *b = c.f1 as f32;
    }
}
#[inline]
pub(crate) unsafe fn eval_index_k1_b(index: &HostRel, k1: *mut f32, b: *mut f32) {
    let c = unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Directory; i0: 2, p0: index.as_ptr()).try_run()) };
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
    index: &HostRel,
    mcxt: Option<&HostMemCtx>,
    dir: *const c_void,
) -> Result<*mut CSiftIndexState, SiftError> {
    unsafe {
        let s = alloc_typed::<CSiftIndexState>(mcxt, 1, true, false)?;
        let _mcxt = crate::dispatch::PgMcxtGuard::switch(crate::host::context_ptr(mcxt));
        let dir_ptr = host_try(|| {
            #[cfg(feature = "host-pg")]
            if !dir.is_null() {
                crate::bm25::sift_dir_copy(dir.cast()).cast()
            } else {
                crate::bm25::sift_dir_read_memo(index.as_ptr())
            }
            #[cfg(not(feature = "host-pg"))]
            if !dir.is_null() { embed_dir_copy(dir.cast()) } else { embed_dir_read_memo(index.as_ptr()) }
        })?;
        let cfg = index_analyzer_config(index.as_ptr())?;
        pg_leaf!(crate::dispatch::Bm25Directory; i0: 6, p0: index.as_ptr(), p1: dir_ptr, u0: u64::from(cfg.hash))
            .try_call()?;
        let analyzer = analyzer_in(RsAnalyzer::open(cfg)?, mcxt).cast();
        let nsegs = eval_dir_nsegs(dir_ptr.cast()).max(1) as usize;
        let priv_segs = alloc_typed(mcxt, nsegs, true, false)?;
        s.write(CSiftIndexState {
            index: index.as_ptr(),
            mcxt: crate::host::context_ptr(mcxt),
            dir: dir_ptr.cast(),
            nfields: c_int::from(cfg.nfields),
            analyzer,
            priv_segs,
        });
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
        let ranges: Vec<_> = opt_slice(srs, n)
            .iter()
            .zip(opt_slice(offs, n))
            .zip(opt_slice(lens, n))
            .map(|((&sr, &off), &len)| EvalMultiRange { sr, off, len })
            .collect();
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
    cx: Option<&HostMemCtx>,
) -> Result<(), SiftError> {
    unsafe {
        pg_leaf!(crate::dispatch::Bm25Query; i0: 1, p0: list_ptr, p1: item, p2: crate::host::context_ptr(cx)).try_call()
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
pub(crate) unsafe fn eval_vis_sb_mask(vis: *mut c_void, sb: u32, allvis: *mut u64) -> Result<(), SiftError> {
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
pub(crate) unsafe fn eval_vis_filter_page(vis: *mut c_void, blk: u32, offmask: *mut u64) -> Result<c_int, SiftError> {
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
    cb: unsafe extern "C" fn(*mut c_void, *mut CItemPointerData, bool, *mut *mut sift_abi::handles::Varlena) -> bool,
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
pub(crate) unsafe fn eval_call_page_step(
    cb: unsafe extern "C" fn(*mut c_void, u32, *const u64) -> bool,
    arg: *mut c_void,
    blk: u32,
    offmask: *const u64,
) -> Result<bool, SiftError> {
    unsafe { host_try(|| cb(arg, blk, offmask)) }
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
    let c = unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Query; i0: 2, p0: posting_list).try_run()) };
    let n = c.i1.max(0) as usize;
    let elems = c.p1.cast::<*mut crate::posting_api::CSiftPostingCursor>();
    for &posting in unsafe { opt_slice(elems, n) } {
        unsafe { sift_post_rewind(posting) };
    }
}
pub(crate) unsafe fn rank_cur_reset_ops(ops_list: *mut sift_abi::PgList) {
    let c = unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Query; i0: 2, p0: ops_list).try_run()) };
    let cursors = c.p1.cast::<*mut SiftCur>();
    for &cur in unsafe { opt_slice(cursors, c.i1.max(0) as usize) } {
        unsafe { (*cur).state = 0 };
    }
}
#[inline]
pub(crate) unsafe fn rank_bridge_intersect_pages(
    bsb: *const crate::eval_abi::CSiftTidBridgeSB,
    fs_pages: *const u64,
    out: *mut u64,
) -> bool {
    unsafe {
        unwrap_or_raise(
            pg_leaf!(crate::dispatch::Bm25Query; i0: 3, p0: bsb.cast_mut(), p1: fs_pages.cast_mut(), p2: out).try_run(),
        )
    }
    .b0
}
#[inline]
pub(crate) unsafe fn rank_hitspill_begin(
    mcxt: &HostMemCtx,
    work_mem_kb: c_int,
    ordered: bool,
) -> Result<*mut c_void, SiftError> {
    #[cfg(feature = "host-pg")]
    {
        unsafe { crate::entry::cache_api::hitspill_begin(mcxt, work_mem_kb, ordered) }.map(|p| p.cast())
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (mcxt, work_mem_kb, ordered);
        Ok(core::ptr::null_mut())
    }
}
#[inline]
pub(crate) unsafe fn rank_hitspill_put(s: *mut c_void, key: u64, root: u64, score: f32) -> Result<(), SiftError> {
    #[cfg(feature = "host-pg")]
    {
        unsafe { crate::entry::cache_api::hitspill_put(s.cast(), key, root, score) }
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
        unsafe { crate::entry::cache_api::hitspill_finish(s.cast()) }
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
        unsafe { crate::entry::cache_api::hitspill_next_pair(s.cast(), key, root, score) }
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
    unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Limits; i0: 1, u0: cur as u64).try_run()) }.u0 as usize
}
#[inline]
pub(crate) fn runs_visit_finish() {
    host_phase_visit(9);
}
#[inline]
pub(crate) unsafe fn runs_test_merge_term(nterms: u32, df: u64) -> Result<(), SiftError> {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 2, i1: 1, u0: u64::from(nterms), u1: df).try_call() }
}
#[inline]
pub(crate) unsafe fn runs_report_progress(
    cb: unsafe extern "C" fn(u64, u64),
    done: u64,
    total: u64,
) -> Result<(), SiftError> {
    unsafe { host_try(|| cb(done, total)) }
}
