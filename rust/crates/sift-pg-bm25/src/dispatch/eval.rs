use crate::analyze::RsAnalyzer;
use crate::analyze_api::analyzer_in;
use crate::dispatch::host_try;
use crate::dispatch::io::{bm25_budget_check, host_phase_visit};
use crate::dispatch::live::index_analyzer_config;
use crate::host::alloc_typed;
use crate::host::unwrap_or_raise;
use crate::seg_abi::CSiftSegment;
#[cfg(feature = "host-pg")]
use crate::seg_abi::OffsetMask;
use crate::seg_abi::PageMask;
use core::ffi::c_int;
#[cfg(not(feature = "host-pg"))]
use core::ffi::c_void;
use sift_abi::handles::SiftDirSnapshot;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_pg_base::abi::engine::CSiftVis;
use sift_pg_base::pg_leaf;
#[repr(C)]
pub(crate) struct EvalMultiRange<'a> {
    pub sr: &'a crate::seg_abi::CSiftStreamReader,
    pub off: u64,
    pub len: u64,
}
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
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn eval_count_gate() -> Result<(), SiftError> {
    unsafe { pg_leaf!(crate::dispatch::Bm25Limits; i0: 2, i1: 0).try_call() }
}
#[inline]
pub(crate) unsafe fn eval_dir_bytes(dir: &SiftDirSnapshot) -> Result<usize, SiftError> {
    unsafe {
        let result =
            pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: core::ptr::from_ref(dir).cast_mut()).try_run()?;
        Ok(result.u1 as usize)
    }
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
    fn embed_sr_prefetch_multi(ranges: *const EvalMultiRange<'_>, n: c_int) -> u64;
}
#[inline]
pub(crate) unsafe fn eval_dir_read(index: &HostRel) -> Result<&mut SiftDirSnapshot, SiftError> {
    unsafe {
        host_try(|| {
            #[cfg(feature = "host-pg")]
            {
                &mut *crate::bm25::sift_dir_read(index.as_ptr()).cast()
            }
            #[cfg(not(feature = "host-pg"))]
            {
                &mut *embed_dir_read(index.as_ptr()).cast()
            }
        })
    }
}
/// The k1 and b of the index of a directory.
///
/// # Safety
/// `dir` must be a live directory snapshot.
#[inline]
pub(crate) unsafe fn eval_dir_k1_b(dir: &SiftDirSnapshot) -> (f32, f32) {
    // SAFETY: the caller upholds the contract.
    let c = unsafe {
        unwrap_or_raise(
            pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: core::ptr::from_ref(dir).cast_mut()).try_run(),
        )
    };
    (c.f0 as f32, c.f1 as f32)
}
/// # Safety
/// `index` must be an open index.
#[inline]
pub(crate) unsafe fn eval_index_k1_b(index: &HostRel) -> (f32, f32) {
    // SAFETY: the caller upholds the contract.
    let c = unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Directory; i0: 2, p0: index.as_ptr()).try_run()) };
    (c.f0 as f32, c.f1 as f32)
}
#[inline]
pub(crate) unsafe fn eval_query_leaves_err(max_leaves: c_int) -> Result<(), SiftError> {
    unsafe { pg_leaf!(crate::dispatch::Bm25Query; i0: 0, i1: i64::from(max_leaves)).try_call() }
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftIndexState {
    pub index: *mut sift_abi::HostRel,
    pub dir: *mut sift_abi::handles::SiftDirSnapshot,
    analyzer: core::ptr::NonNull<RsAnalyzer>,
    pub nfields: c_int,
    pub mcxt: *mut sift_abi::HostMemCtx,
    pub priv_segs: *mut *mut CSiftSegment,
}

impl CSiftIndexState {
    pub(crate) fn analyzer(&self) -> &RsAnalyzer {
        unsafe { self.analyzer.as_ref() }
    }
}
pub(crate) unsafe fn eval_state_open_dir<'a>(
    index: &'a HostRel,
    mcxt: Option<&'a HostMemCtx>,
    dir: Option<&SiftDirSnapshot>,
) -> Result<&'a mut CSiftIndexState, SiftError> {
    unsafe {
        let s = alloc_typed::<CSiftIndexState>(mcxt, 1, true, false)?.as_mut_ptr().cast::<CSiftIndexState>();
        let _mcxt = crate::dispatch::switch_context(mcxt);
        let dir_ptr = host_try(|| {
            #[cfg(feature = "host-pg")]
            if let Some(dir) = dir {
                crate::bm25::sift_dir_copy(core::ptr::from_ref(dir).cast()).cast()
            } else {
                crate::bm25::sift_dir_read_memo(index.as_ptr())
            }
            #[cfg(not(feature = "host-pg"))]
            if let Some(dir) = dir {
                embed_dir_copy(core::ptr::from_ref(dir).cast())
            } else {
                embed_dir_read_memo(index.as_ptr())
            }
        })?;
        let cfg = index_analyzer_config(index)?;
        pg_leaf!(crate::dispatch::Bm25Directory; i0: 6, p0: index.as_ptr(), p1: dir_ptr, u0: u64::from(cfg.hash))
            .try_call()?;
        let analyzer = core::ptr::NonNull::from(analyzer_in(RsAnalyzer::open(cfg)?, mcxt));
        let nsegs = crate::dispatch::live::pg_dir_segs(&*dir_ptr.cast()).len().max(1);
        let priv_segs = alloc_typed::<*mut CSiftSegment>(mcxt, nsegs, true, false)?.as_mut_ptr().cast();
        s.write(CSiftIndexState {
            index: index.as_ptr(),
            mcxt: crate::host::pg_mcxt_current(),
            dir: dir_ptr.cast(),
            nfields: c_int::from(cfg.nfields),
            analyzer,
            priv_segs,
        });
        Ok(&mut *s)
    }
}
pub(crate) unsafe fn eval_sr_prefetch_multi(ranges: &[EvalMultiRange<'_>]) -> Result<(), SiftError> {
    unsafe {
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
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn eval_vis_sb_mask(vis: &mut CSiftVis, sb: u32, allvis: &mut PageMask) -> Result<(), SiftError> {
    unsafe { host_try(|| crate::bm25::sift_vis_sb_mask(vis, sb, allvis.as_mut_ptr())) }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn eval_vis_filter_page(
    vis: &mut CSiftVis,
    blk: u32,
    offmask: &mut OffsetMask,
) -> Result<c_int, SiftError> {
    unsafe { host_try(|| crate::bm25::sift_vis_filter_page(vis, blk, offmask.as_mut_ptr())) }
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
#[inline]
pub(crate) fn rank_bridge_intersect_pages(
    bsb: &crate::eval_abi::CSiftTidBridgeSB,
    fs_pages: &PageMask,
    out: &mut PageMask,
) -> bool {
    let (bsb, fs, out) = (core::ptr::from_ref(bsb).cast_mut(), fs_pages.as_ptr().cast_mut(), out.as_mut_ptr());
    // SAFETY: the host reads one bridge and one page mask and writes one page mask.
    unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Query; i0: 3, p0: bsb, p1: fs, p2: out).try_run()) }.b0
}
#[cfg(feature = "host-pg")]
pub(crate) use crate::entry::cache_api::HitSpill;

#[cfg(not(feature = "host-pg"))]
#[derive(Debug)]
pub(crate) enum HitSpill {}

#[cfg(not(feature = "host-pg"))]
impl HitSpill {
    pub(crate) fn put(&mut self, _: u64, _: u64, _: f32) -> Result<(), SiftError> {
        match *self {}
    }
    pub(crate) fn finish(&mut self) -> Result<(), SiftError> {
        match *self {}
    }
    pub(crate) fn next(&mut self) -> Result<Option<crate::rank_abi::CSiftParHit>, SiftError> {
        match *self {}
    }
}

pub(crate) unsafe fn rank_hitspill_begin(
    mcxt: &HostMemCtx,
    work_mem_kb: c_int,
    ordered: bool,
) -> Result<Option<HitSpill>, SiftError> {
    #[cfg(feature = "host-pg")]
    unsafe {
        crate::entry::cache_api::hitspill_begin(mcxt, work_mem_kb, ordered).map(Some)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (mcxt, work_mem_kb, ordered);
        Ok(None)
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
