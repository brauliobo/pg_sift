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

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftIndexState {
    pub index: *mut sift_abi::HostRel,
    pub dir: *mut c_void,
    pub analyzer: *mut c_void,
    pub nfields: c_int,
    pub mcxt: *mut sift_abi::HostMemCtx,
    pub priv_segs: *mut *mut CSiftSegment,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLeafTerm {
    pub term: *mut c_char,
    pub len: c_int,
    pub info: SiftTermInfo,
    pub blob_pinned: bool,
    pub blob: *const u8,
    pub w: f32,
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
    pub(crate) mtab: *mut crate::dispatch::eval::RsWbufMtab,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CWbufTermEnt {
    pub term: [u8; SIFT_MAX_TERM_BYTES + 1],
    pub df: u32,
}
sift_pg_base::from_zeros!(CWbufTermEnt);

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
pub use sift_pg_base::abi::engine::SiftFilterSB as CSiftFilterSB;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftFilter {
    pub sb: *mut CSiftFilterSB,
    pub nsb: i64,
    pub row: *mut OffsetMask,
    pub nrow: i64,
    pub exact_pages: i64,
    pub lossy_pages: i64,
    pub tuples: i64,
    pub mcxt: *mut sift_abi::HostMemCtx,
    pub capsb: i64,
    pub caprow: i64,
}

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
    pub(crate) fn get(&self, i: usize) -> &CSiftSegment {
        unsafe { self.slots()[i].0.as_ref() }
    }
    pub(crate) fn get_mut(&mut self, i: usize) -> &mut CSiftSegment {
        unsafe { self.slots_mut()[i].0.as_mut() }
    }
    pub(crate) fn iter(&self) -> impl Iterator<Item = &CSiftSegment> {
        self.slots().iter().map(|slot| unsafe { slot.0.as_ref() })
    }
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = &mut CSiftSegment> {
        self.slots_mut().iter_mut().map(|slot| unsafe { slot.0.as_mut() })
    }
    /// Each directory entry has a separate segment. Plans bound to one state must run sequentially.
    pub(crate) unsafe fn bind(
        st: &mut CSiftIndexState,
    ) -> Result<(Self, crate::posting::PostingSlice<i32>), sift_host::SiftError> {
        unsafe {
            let count = eval_dir_nsegs(st.dir);
            let n = count.max(1) as usize;
            let cx = st.mcxt.as_ref();
            let slots = crate::host::alloc_typed::<PlanSegmentSlot>(cx, n, false, false)?;
            let buffers = crate::host::alloc_typed::<i32>(cx, n, false, false)?;
            let mut len = 0;
            let mut nw = 0;
            for i in 0..count {
                if (*eval_dir_seg(st.dir, i)).kind == sift_abi::format::SIFT_SEG_IMMUTABLE {
                    slots
                        .add(len)
                        .write(PlanSegmentSlot(NonNull::from(crate::eval::relax::state_segment(st, i as usize)?)));
                    len += 1;
                } else {
                    buffers.add(nw).write(i);
                    nw += 1;
                }
            }
            Ok((
                Self(Some(NonNull::from(crate::guard::opt_slice_mut(slots, len)))),
                crate::posting::PostingSlice::bind(crate::guard::opt_slice(buffers, nw)),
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
    pub(crate) wbufno: crate::posting::PostingSlice<i32>,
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
pub struct CIterCurs {
    pub leafpc: *mut *mut *mut c_void,
    pub pos: *mut c_void,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CSegCurs {
    pub posting: *mut sift_abi::PgList,
    pub ops: *mut sift_abi::PgList,
    pub leafpc: *mut *mut *mut c_void,
    pub leafor: *mut *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMatchIter {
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
    pub pos: *mut c_void,
    pub curs: *mut CIterCurs,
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

pub(crate) use crate::dispatch::eval::eval_call_next_range;
#[cfg(feature = "host-pg")]
pub(crate) use crate::dispatch::eval::eval_count_gate;
pub(crate) use crate::dispatch::eval::eval_cs_append;
pub(crate) use crate::dispatch::eval::eval_dir_bytes;
pub(crate) use crate::dispatch::eval::eval_dir_k1_b;
pub(crate) use crate::dispatch::eval::eval_dir_nsegs;
pub(crate) use crate::dispatch::eval::eval_dir_read;
pub(crate) use crate::dispatch::eval::eval_dir_seg;
pub(crate) use crate::dispatch::eval::eval_index_k1_b;
pub(crate) use crate::dispatch::eval::eval_limit_plan_expansions;
pub(crate) use crate::dispatch::eval::eval_limit_query_leaves;
pub(crate) use crate::dispatch::eval::eval_max_expansions;
pub(crate) use crate::dispatch::eval::eval_mtab_inc;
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
pub unsafe fn eval_tidbridge_block_mask(
    br: *const CSiftTidBridge,
    sb: *const CSiftTidBridgeSB,
    block: c_int,
    out: *mut OffsetMask,
) {
    // SAFETY: caller upholds `sift_tidbridge_block_mask` contract.
    let _ = unsafe {
        sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_block_mask(
            br.cast(),
            sb.cast(),
            block,
            out,
            core::ptr::null_mut(),
        )
    };
}

///
/// # Safety
/// `br` must be a valid `SiftTidBridge` pointer.
#[inline]
pub unsafe fn eval_tidbridge_probe_tid(br: *const CSiftTidBridge, key: u64) -> c_int {
    // SAFETY: caller upholds `sift_tidbridge_probe_tid` contract.
    unsafe {
        sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_probe_tid(br.cast(), key, core::ptr::null_mut()) as i32
    }
}
