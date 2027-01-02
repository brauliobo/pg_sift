//! Shared `#[repr(C)]` evaluator/ranker ABI types and zero-longjmp host
//! callback declarations for `bm25::{eval,iter,count,wbind,tail,prefix}`.

use crate::seg_abi::{OffsetMask, PageMask};
use core::ffi::{c_char, c_int, c_void};
use core::ptr::NonNull;

use crate::SiftTermInfo;
use crate::bm25_kern::SiftBm25;
use sift_pg_core::bm25::simd::SiftGrp;

use super::seg_abi::{CItemPointerData, CSiftAttrTest, CSiftSegment, SIFT_MAX_FIELDS, SIFT_MAX_TERM_BYTES};

pub(crate) use sift_pg_base::abi::consts_shared::{SQ_PHRASE, SQ_PREFIX, SQ_TERM};
pub(crate) const SQ_ALL: u32 = 6;
pub(crate) use sift_pg_base::abi::consts_shared::{SQ_AND, SQ_NOT, SQ_OR};
pub(crate) const SQ_NOTHING: u32 = 10;

pub(crate) const EN_NOTHING: c_int = 0;
pub(crate) const EN_LEAF: c_int = 1;
pub(crate) const EN_AND: c_int = 2;
pub(crate) const EN_OR: c_int = 3;
pub(crate) const EN_NOT: c_int = 4;
pub(crate) const EN_ALL: c_int = 5;

pub(crate) use crate::consts::{SIFT_BIND_CAPPED, SIFT_BIND_SCORE, SIFT_PREFIX_KEY_MAX, SIFT_PREFIX_SEP};
pub(crate) const SIFT_BIND_NO_READS: c_int = 0x04;
pub(crate) use sift_pg_base::abi::consts::SIFT_TIDPROBE_NO;
pub(crate) const WIDE_MAX_MAX: c_int = 64;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftQNode {
    pub kind: c_int,
    pub boost: f32,
    pub loc: c_int,
    pub fuzzy: c_int,
    pub text: *mut c_char,
    pub textlen: c_int,
    pub nterms: c_int,
    pub terms: *mut *mut c_char,
    pub termlens: *mut c_int,
    pub offs: *mut c_int,
    pub nchild: c_int,
    pub child: *mut *mut CSiftQNode,
    pub fieldname: *mut c_char,
    pub field: u8,
    pub gram: bool,
    pub leafno: c_int,
    pub re: *mut c_void,
    pub headlen: c_int,
    pub tail: *mut u32,
    pub ntail: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftQuery {
    pub root: *mut CSiftQNode,
    pub nleaves: c_int,
    pub analyzed: bool,
    pub needs_recheck: bool,
}

pub use crate::dispatch::eval::CSiftIndexState;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLeafTerm {
    pub term: *mut c_char,
    pub len: c_int,
    pub info: SiftTermInfo,
    blob_pinned: bool,
    blob: Option<NonNull<u8>>,
    pub w: f32,
}

impl CLeafTerm {
    pub(crate) fn bind_blob(&mut self, blob: Option<&[u8]>, pinned: bool) {
        self.blob = blob.and_then(|b| NonNull::new(b.as_ptr().cast_mut()));
        self.blob_pinned = pinned;
    }
    pub(crate) fn resident(&self) -> bool {
        self.blob.is_some()
    }
    pub(crate) fn open_resident<'p>(
        &self,
        cx: Option<&'p sift_abi::HostMemCtx>,
    ) -> Option<crate::posting_api::RankPosting<'p>> {
        self.blob.map(|ptr| unsafe {
            let pc = crate::posting_api::sift_post_open_blob(
                &self.info,
                crate::guard::opt_slice(ptr.as_ptr(), crate::posting_api::blob_len_checked(&self.info)),
                cx,
            );
            crate::posting_api::RankPosting::bind(&mut *pc)
        })
    }
    pub(crate) fn release_blob(&mut self) {
        if let Some(blob) = self.blob.take()
            && !self.blob_pinned
        {
            unsafe { crate::host::pg_pfree(blob.as_ptr()) };
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CEvalLeaf {
    pub node: *const CSiftQNode,
    pub field: u8,
    pub m: *mut crate::matcher::TermMatcher,
    pub hash: u32,
    pub gram: bool,
    pub scoring: bool,
    pub phrase: *const CSiftQNode,
    pub optional: c_int,
    pub wide: *mut c_char,
    pub widelen: c_int,
    pub wide_key: *mut c_char,
    pub wide_keylen: c_int,
    pub deferred: bool,
    pub wide_w: f32,
    pub warm: bool,
    pub warm_theta: f32,
    pub warm_k: i64,
    pub tail_mb: *mut u8,
    pub all_mb: *mut u8,
    pub tail_none: f64,
    pub tail_postings: f64,
    pub tail_terms: f64,
    pub nterms: *mut c_int,
    pub terms: *mut *mut CLeafTerm,
    pub nuniq: c_int,
    pub uniq: *mut *mut CLeafTerm,
    mtab: Option<NonNull<WbufTerms>>,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CWbufTermEnt {
    pub term: [u8; SIFT_MAX_TERM_BYTES + 1],
    pub df: u32,
}
sift_pg_base::from_zeros!(CWbufTermEnt);

type WbufTerms = std::collections::HashMap<[u8; SIFT_MAX_TERM_BYTES + 1], CWbufTermEnt>;
impl CEvalLeaf {
    pub(crate) fn wbuf_terms(&self) -> Option<&WbufTerms> {
        self.mtab.map(|table| unsafe { table.as_ref() })
    }

    crate::pg_safe_methods! {
    pub(crate) fn wbuf_term(
        &mut self,
        context: Option<&sift_abi::HostMemCtx>,
        term: [u8; SIFT_MAX_TERM_BYTES + 1],
    ) -> Result<&mut CWbufTermEnt, sift_host::SiftError> {
            let table = match self.mtab.as_mut() {
                Some(table) => table.as_mut(),
                None => {
                    let table = crate::host::own_box(context, WbufTerms::new())?;
                    self.mtab.insert(NonNull::from(&mut *table)).as_mut()
                }
            };
            Ok(table.entry(term).or_insert(CWbufTermEnt { term, df: 0 }))
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CWbufTfs {
    pub dl: u16,
    pub nfields: u8,
    pub n: i32,
    pub field_dl: *const u16,
    pub leaf: *const i32,
    pub tf: *const u8,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CWbufHit {
    pub key: u64,
    pub score: f32,
    pub needs_heap: bool,
    pub tfs: *mut CWbufTfs,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CEvalNode {
    pub kind: c_int,
    pub leaf: c_int,
    pub nchild: c_int,
    pub child: *mut *mut CEvalNode,
    pub phrase: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPhraseCheck {
    pub nterms: c_int,
    pub leaf: *mut c_int,
    pub order: *mut c_int,
    pub offs: *mut c_int,
    pub required: bool,
    pub exclude: bool,
    pub node: *mut CEvalNode,
}

pub use sift_bm25::eval_wire_types::{CSharedHit, CSiftPlanStats};
pub use sift_pg_base::abi::engine::{SiftFilter as CSiftFilter, SiftFilterSB as CSiftFilterSB};

pub use sift_pg_base::abi::shared_types::{CSiftPageMatch, CSiftTidBridge, CSiftTidBridgeMap, CSiftTidBridgeSB};

#[derive(Debug)]
struct PlanSegmentSlot(NonNull<CSiftSegment>);

#[repr(transparent)]
#[derive(Debug, Default)]
pub(crate) struct PlanSegments(Option<NonNull<[PlanSegmentSlot]>>);

impl PlanSegments {
    fn slots(&self) -> &[PlanSegmentSlot] {
        self.0.map_or(&[], |slots| unsafe { slots.as_ref() })
    }
    fn slots_mut(&mut self) -> &mut [PlanSegmentSlot] {
        self.0.as_mut().map_or(&mut [], |slots| unsafe { slots.as_mut() })
    }
    pub(crate) fn len(&self) -> usize {
        self.slots().len()
    }
    crate::pg_safe_methods! {
    pub(crate) fn get(&self, i: usize) -> &CSiftSegment { self.slots()[i].0.as_ref() }
    pub(crate) fn get_mut(&mut self, i: usize) -> &mut CSiftSegment { self.slots_mut()[i].0.as_mut() }
    }
    pub(crate) fn iter(&self) -> impl Iterator<Item = &CSiftSegment> {
        self.slots().iter().map(|slot| unsafe { slot.0.as_ref() })
    }
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = &mut CSiftSegment> {
        self.slots_mut().iter_mut().map(|slot| unsafe { slot.0.as_mut() })
    }
    crate::pg_safe_methods! {
    /// Each directory entry has a separate segment. Plans bound to one state must run sequentially.
    pub(crate) fn bind(st: &mut CSiftIndexState) -> Result<(Self, crate::host::CxSlice<i32>), sift_host::SiftError> {
            let entries = crate::dispatch::live::pg_dir_segs(&*st.dir);
            let n = entries.len().max(1);
            let cx = st.mcxt.as_ref();
            let slots = crate::host::alloc_typed::<PlanSegmentSlot>(cx, n, false, false)?;
            let buffers = crate::host::alloc_typed::<i32>(cx, n, false, false)?;
            let mut len = 0;
            let mut nw = 0;
            for (i, entry) in entries.iter().enumerate() {
                if entry.kind == sift_abi::format::SIFT_SEG_IMMUTABLE {
                    slots[len].write(PlanSegmentSlot(NonNull::from(crate::eval::relax::state_segment(st, i)?)));
                    len += 1;
                } else {
                    buffers[nw].write(i as i32);
                    nw += 1;
                }
            }
            Ok((
                Self(Some(NonNull::from(crate::guard::opt_slice_mut(slots.as_mut_ptr().cast(), len)))),
                crate::host::CxSlice::bind(crate::guard::opt_slice(buffers.as_ptr().cast(), nw)),
            ))
        }
    }
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftPlan {
    pub st: *mut CSiftIndexState,
    pub mcxt: *mut sift_abi::HostMemCtx,
    pub(crate) segments: PlanSegments,
    pub(crate) wbufno: crate::host::CxSlice<i32>,
    pub mhit: *mut CWbufHit,
    pub nmhit: i64,
    pub seg_ndocs: u64,
    pub seg_sum_dl: u64,
    pub wbuf_ndocs: u64,
    pub wbuf_sum_dl: u64,
    pub nleaves: c_int,
    pub maxleaves: c_int,
    pub exp_budget: c_int,
    pub exp_used: c_int,
    pub ndeferred: c_int,
    pub leaves: *mut CEvalLeaf,
    pub root: *mut CEvalNode,
    pub sure: *mut CEvalNode,
    pub queries: *mut *mut CSiftQuery,
    pub nqueries: c_int,
    pub recheck: bool,
    pub phr: *mut CPhraseCheck,
    pub nphr: c_int,
    pub phrcap: c_int,
    pub pleaf: *mut c_int,
    pub npleaf: c_int,
    pub phok: *mut bool,
    pub segheap: *mut bool,
    pub wbuf_heap: bool,
    pub heap: bool,
    pub score_root: *mut CEvalNode,
    pub complement: bool,
    pub rescore: bool,
    pub capped: bool,
    pub no_reads: bool,
    pub scoring: bool,
    pub filter: *const CSiftFilter,
    pub bridge: *const CSiftTidBridge,
    pub attrs: *const CSiftAttrTest,
    pub nattrs: c_int,
    pub bm: SiftBm25,
    pub nfields: c_int,
    pub fmask: u32,
    pub fscored: bool,
    pub seg_fdocs: u64,
    pub seg_fsum: [u64; SIFT_MAX_FIELDS],
    pub wbuf_fdocs: u64,
    pub wbuf_fsum: [u64; SIFT_MAX_FIELDS],
    pub bmf: [SiftBm25; SIFT_MAX_FIELDS],
    pub stats: CSiftPlanStats,
}
impl CSiftPlan {
    crate::pg_safe_methods! {
    #[inline]
    pub(crate) fn leaves(&self) -> &[CEvalLeaf] { sift_pg_base::guard::opt_slice(self.leaves, self.nleaves.max(0) as usize) }
    #[inline]
    pub(crate) fn mhits(&self) -> &[CWbufHit] { sift_pg_base::guard::opt_slice(self.mhit, self.nmhit.max(0) as usize) }
    #[inline]
    pub(crate) fn attrs(&self) -> &[CSiftAttrTest] { sift_pg_base::guard::opt_slice(self.attrs, self.nattrs.max(0) as usize) }
    #[inline]
    pub(crate) fn phrases(&self) -> &[CPhraseCheck] { sift_pg_base::guard::opt_slice(self.phr, self.nphr.max(0) as usize) }
    #[inline]
    pub(crate) fn pleafs(&self) -> &[c_int] { sift_pg_base::guard::opt_slice(self.pleaf, self.npleaf.max(0) as usize) }
    #[inline]
    pub(crate) fn segheap(&self) -> &[bool] { sift_pg_base::guard::opt_slice(self.segheap, self.segments.len()) }
    #[inline]
    pub(crate) fn leaves_mut(&mut self) -> &mut [CEvalLeaf] { sift_pg_base::guard::opt_slice_mut(self.leaves, self.nleaves.max(0) as usize) }
    #[inline]
    pub(crate) fn mcxt_ref(&self) -> Option<&sift_abi::HostMemCtx> { self.mcxt.as_ref() }
    #[inline]
    pub(crate) fn filter_ref(&self) -> Option<&CSiftFilter> { self.filter.as_ref() }
    #[inline]
    pub(crate) fn bridge_ref(&self) -> Option<&CSiftTidBridge> { self.bridge.as_ref() }
    }
}
impl CEvalLeaf {
    crate::pg_safe_methods! {
    #[inline]
    pub(crate) fn nterms_at(&self, s: usize) -> usize { sift_pg_base::guard::opt_slice(self.nterms, s + 1)[s] as usize }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSharedBind {
    pub dir_len: usize,
    pub seg_ndocs: u64,
    pub seg_sum_dl: u64,
    pub wbuf_ndocs: u64,
    pub wbuf_sum_dl: u64,
    pub seg_fdocs: u64,
    pub seg_fsum: [u64; SIFT_MAX_FIELDS],
    pub wbuf_fdocs: u64,
    pub wbuf_fsum: [u64; SIFT_MAX_FIELDS],
    pub nmhit: i64,
    pub nleaves: c_int,
}
sift_pg_base::from_zeros!(CSharedBind);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CIterCurs<'p> {
    pub leafpc: *mut *mut *mut c_void,
    pub pos: *mut crate::phrase_api::CPosCtx<'p>,
}

#[derive(Debug, Default)]
pub(crate) struct CSegCurs<'p> {
    pub posting: Vec<crate::posting_api::RankPosting<'p>>,
    pub ops: Vec<crate::cursor_ops::CursorLink<'p>>,
    pub leafpc: *mut *mut *mut c_void,
    pub leafor: *mut *mut c_void,
}
impl<'p> CSegCurs<'p> {
    pub(crate) fn take_cursors(&mut self) -> Self {
        Self { posting: core::mem::take(&mut self.posting), ops: core::mem::take(&mut self.ops), ..Self::default() }
    }
    pub(crate) fn restore_cursors(&mut self, other: Self) {
        self.ops = other.ops;
        self.posting = other.posting;
    }
    pub(crate) fn track(&mut self, c: &mut crate::SiftCur<'p>) {
        self.ops.push(crate::cursor_ops::CursorLink::bind(Some(c)));
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMatchIter<'p> {
    pub zero: bool,
    pub plan: *mut CSiftPlan,
    pub root: *mut *mut c_void,
    pub sure: *mut *mut c_void,
    pub grp: *mut *const SiftGrp,
    pub mpos: i64,
    pub next_sb: u32,
    pub bridge_pos: u32,
    pub flt_pos: i64,
    pub sb_end: u32,
    pub next_range: Option<unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32) -> bool>,
    pub range_arg: *mut c_void,
    pub sb: u32,
    pub page: c_int,
    pub pages: PageMask,
    pub om: *mut OffsetMask,
    pub pos: *mut crate::phrase_api::CPosCtx<'p>,
    pub curs: *mut CIterCurs<'p>,
    pub heap: PageMask,
    pub spages: PageMask,
    pub som: *mut OffsetMask,
    pub apages: PageMask,
    pub aom: *mut OffsetMask,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftGroupCounts {
    pub nkeys: c_int,
    pub ngroups: c_int,
    pub cap: c_int,
    pub htcap: u32,
    pub keys: *mut i64,
    pub nulls: *mut u8,
    pub counts: *mut i64,
    pub slots: *mut u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTopTerm {
    pub term: *mut c_char,
    pub len: c_int,
    pub mb: u8,
    pub ldf: f64,
    pub info: *mut SiftTermInfo,
}

#[derive(Copy, Clone, Debug)]
pub struct CTopTerms {
    pub e: c_int,
    pub n: c_int,
    pub t: *mut CTopTerm,
}

#[inline]
pub(crate) fn sum_ub_slack(nleaves: c_int) -> f64 {
    1.0 + f64::from(nleaves + 1) / 8_388_608.0
}

#[inline]
pub(crate) const fn sift_key_from_tid(tid: CItemPointerData) -> u64 {
    tid.to_u64()
}

#[inline]
pub(crate) const fn sift_key_to_tid(k: u64) -> CItemPointerData {
    CItemPointerData::new((k >> 16) as u32, (k & 0xFFFF) as u16)
}

pub(crate) use crate::eval_direct::*;

#[cfg(feature = "host-pg")]
pub(crate) use crate::dispatch::eval::eval_count_gate;
pub(crate) use crate::dispatch::eval::eval_dir_bytes;
pub(crate) use crate::dispatch::eval::eval_dir_k1_b;
pub(crate) use crate::dispatch::eval::eval_dir_read;
pub(crate) use crate::dispatch::eval::eval_index_k1_b;
pub(crate) use crate::dispatch::eval::eval_limit_plan_expansions;
pub(crate) use crate::dispatch::eval::eval_limit_query_leaves;
pub(crate) use crate::dispatch::eval::eval_max_expansions;
pub(crate) use crate::dispatch::eval::eval_prefix_budget;
pub(crate) use crate::dispatch::eval::eval_query_leaves_err;
pub(crate) use crate::dispatch::eval::eval_sr_prefetch_multi;
#[cfg(feature = "host-pg")]
pub(crate) use crate::dispatch::eval::eval_vis_filter_page;
#[cfg(feature = "host-pg")]
pub(crate) use crate::dispatch::eval::eval_vis_sb_mask;
pub(crate) use crate::dispatch::stats::eval_prefix_stat;
pub(crate) use crate::dispatch::stats::eval_tail_stat;

///
/// # Safety
/// `br`, `sb`, and `out` must be valid pointers for `sift_tidbridge_block_mask`.
#[inline]
pub fn eval_tidbridge_block_mask(br: &CSiftTidBridge, sb: &CSiftTidBridgeSB, block: c_int, out: &mut [OffsetMask]) {
    // SAFETY: caller upholds `sift_tidbridge_block_mask` contract.
    let _ = unsafe {
        sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_block_mask(
            core::ptr::from_ref(br).cast_mut().cast(),
            core::ptr::from_ref(sb).cast_mut().cast(),
            block,
            out.as_mut_ptr(),
            core::ptr::null_mut(),
        )
    };
}

crate::pg_safe_fns! {
///
/// # Safety
/// `br` must be a valid `SiftTidBridge` pointer.
#[inline]
pub fn eval_tidbridge_probe_tid(br: &CSiftTidBridge, key: u64) -> c_int {
        sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_probe_tid(
            core::ptr::from_ref(br).cast_mut().cast(),
            key,
            core::ptr::null_mut(),
        ) as i32
    }
}
