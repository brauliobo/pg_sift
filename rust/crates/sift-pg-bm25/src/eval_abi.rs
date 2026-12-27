//! Shared `#[repr(C)]` evaluator/ranker ABI types and zero-longjmp host
//! callback declarations for `bm25::{eval,iter,count,wbind,tail,prefix}`.

use core::ffi::{c_char, c_int, c_void};
use sift_abi::format::SIFT_OFFMASK_WORDS;

use crate::SiftTermInfo;
use crate::bm25_kern::SiftBm25;
use sift_pg_core::bm25::simd::SiftGrp;

use super::seg_abi::{
    CItemPointerData, CSiftAttrTest, CSiftSegment, SIFT_MAX_FIELDS, SIFT_MAX_TERM_BYTES,
    SIFT_PAGEMASK_WORDS,
};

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

pub(crate) use crate::consts::{
    SIFT_BIND_CAPPED, SIFT_BIND_SCORE, SIFT_PREFIX_KEY_MAX, SIFT_PREFIX_SEP,
};
pub(crate) const SIFT_BIND_NO_READS: c_int = 0x04;
#[allow(unused_imports)]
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
    pub m: *mut c_void,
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
    pub mtab: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CWbufTermEnt {
    pub term: [u8; SIFT_MAX_TERM_BYTES + 1],
    pub df: u32,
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

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPlanStats {
    pub ndocs: f64,
    pub avgdl: f64,
    pub nsegments: c_int,
    pub nwbuf: c_int,
    pub sb_scanned: i64,
    pub blocks_scored: i64,
    pub blocks_skipped: i64,
    pub candidates: i64,
    pub verified: i64,
    pub searches: i64,
    pub theta: f32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftFilterSB {
    pub sb: u32,
    pub row: u32,
    pub pages: [u64; SIFT_PAGEMASK_WORDS],
    pub lossy: [u64; SIFT_PAGEMASK_WORDS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftFilter {
    pub sb: *mut CSiftFilterSB,
    pub nsb: i64,
    pub row: *mut [u64; SIFT_OFFMASK_WORDS],
    pub nrow: i64,
    pub exact_pages: i64,
    pub lossy_pages: i64,
    pub tuples: i64,
    pub mcxt: *mut sift_abi::HostMemCtx,
    pub capsb: i64,
    pub caprow: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTidBridgeSB {
    pub sb: u32,
    pub first_page_idx: u32,
    pub page_mask: [u64; SIFT_PAGEMASK_WORDS],
    pub lossy_mask: [u64; SIFT_PAGEMASK_WORDS],
    pub sb_blk_bloom: u64,
    pub active_pages: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTidBridgeMap {
    pub key: *mut u32,
    pub val: *mut u32,
    pub mask: u32,
    pub n: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTidBridge {
    pub mcxt: *mut sift_abi::HostMemCtx,
    pub flags: u32,
    pub mem_budget: usize,
    pub finalized: bool,
    pub sbs: *mut CSiftTidBridgeSB,
    pub nsbs: u32,
    pub sb_cap: u32,
    pub pages: *mut c_void,
    pub npages: u32,
    pub page_cap: u32,
    pub array_pool: *mut u16,
    pub array_len: u32,
    pub array_cap: u32,
    pub bm_pool: *mut [u64; SIFT_OFFMASK_WORDS],
    pub bm_len: u32,
    pub bm_cap: u32,
    pub scores: *mut f32,
    pub rowlocs: *mut c_void,
    pub ntids: u64,
    pub min_tid: u64,
    pub max_tid: u64,
    pub blk_bloom_union: u64,
    pub pblk: *mut u32,
    pub pending: *mut c_void,
    pub npending: u64,
    pub pending_cap: u64,
    pub sb_map: CSiftTidBridgeMap,
    pub page_map: CSiftTidBridgeMap,
    pub hot_sb: u32,
    pub hot_page: u32,
    pub hot_blk: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPlan {
    pub st: *mut CSiftIndexState,
    pub mcxt: *mut sift_abi::HostMemCtx,
    pub nsegs: c_int,
    pub segno: *mut c_int,
    pub seg: *mut *mut CSiftSegment,
    pub nwbuf: c_int,
    pub wbufno: *mut c_int,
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
pub struct CSharedHit {
    pub key: u64,
    pub score: f32,
    pub needs_heap: bool,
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

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CIterCurs {
    pub leafpc: *mut *mut *mut c_void,
    pub pos: *mut c_void,
}

#[derive(Copy, Clone, Debug)]
pub struct CSegCurs {
    pub posting: *mut c_void,
    pub ops: *mut c_void,
    pub leafpc: *mut *mut *mut c_void,
    pub leafor: *mut *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPageMatch {
    pub blk: u32,
    pub offmask: [u64; SIFT_OFFMASK_WORDS],
    pub sure: [u64; SIFT_OFFMASK_WORDS],
    pub attr_sure: [u64; SIFT_OFFMASK_WORDS],
    pub recheck: bool,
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
    pub pages: [u64; SIFT_PAGEMASK_WORDS],
    pub om: *mut [u64; SIFT_OFFMASK_WORDS],
    pub pos: *mut c_void,
    pub curs: *mut CIterCurs,
    pub heap: [u64; SIFT_PAGEMASK_WORDS],
    pub spages: [u64; SIFT_PAGEMASK_WORDS],
    pub som: *mut [u64; SIFT_OFFMASK_WORDS],
    pub apages: [u64; SIFT_PAGEMASK_WORDS],
    pub aom: *mut [u64; SIFT_OFFMASK_WORDS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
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

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWbufDoc {
    pub tid: CItemPointerData,
    pub dl: u16,
    pub nfields: u8,
    pub field_dl: *const u16,
    pub nterms: u32,
    pub deleted: bool,
    pub has_pos: bool,
    pub hash: *const u32,
    pub tf: *const u8,
    pub len: *const u8,
    pub terms: *const u8,
    pub poslen: *const u16,
    pub pos: *const u8,
}

#[cfg(feature = "host-pg")]
impl CSiftWbufDoc {
    #[inline]
    pub(crate) const fn zeroed() -> Self {
        Self {
            tid: CItemPointerData::new(0, 0),
            dl: 0,
            nfields: 0,
            field_dl: core::ptr::null(),
            nterms: 0,
            deleted: false,
            has_pos: false,
            hash: core::ptr::null(),
            tf: core::ptr::null(),
            len: core::ptr::null(),
            terms: core::ptr::null(),
            poslen: core::ptr::null(),
            pos: core::ptr::null(),
        }
    }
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

#[allow(unused_imports)]
pub(crate) use crate::dispatch::eval::eval_call_group_verify;
pub(crate) use crate::dispatch::eval::eval_call_next_range;
pub(crate) use crate::dispatch::eval::eval_call_page_fn;
pub(crate) use crate::dispatch::eval::eval_call_page_step;
pub(crate) use crate::dispatch::eval::eval_call_verify;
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
pub(crate) use crate::dispatch::eval::eval_mtab_count;
pub(crate) use crate::dispatch::eval::eval_mtab_dump;
pub(crate) use crate::dispatch::eval::eval_mtab_inc;
pub(crate) use crate::dispatch::eval::eval_prefix_budget;
pub(crate) use crate::dispatch::eval::eval_query_leaves_err;
pub(crate) use crate::dispatch::eval::eval_sr_prefetch_multi;
pub(crate) use crate::dispatch::eval::eval_vis_filter_page;
pub(crate) use crate::dispatch::eval::eval_vis_sb_mask;
pub(crate) use crate::dispatch::eval::eval_wbuf_bloom_has;
pub(crate) use crate::dispatch::eval::eval_wbuf_finish;
pub(crate) use crate::dispatch::eval::eval_wbuf_has_field_totals;
pub(crate) use crate::dispatch::eval::eval_wbuf_next;
pub(crate) use crate::dispatch::eval::eval_wbuf_open;
#[allow(unused_imports)]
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
    out: *mut [u64; SIFT_OFFMASK_WORDS],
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
        sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_probe_tid(
            br.cast(),
            key,
            core::ptr::null_mut(),
        ) as c_int
    }
}
