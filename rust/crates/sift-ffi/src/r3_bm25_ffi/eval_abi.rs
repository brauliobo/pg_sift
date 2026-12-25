//! Shared `#[repr(C)]` evaluator/ranker ABI types and zero-longjmp host
//! callback declarations for `r3_bm25_ffi::{eval,iter,count,wbind,tail,prefix}`.

use core::ffi::{c_char, c_int, c_void};
use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_simd::SiftGrp;
use crate::flip1_bm25::{SiftSegEntry, SiftTermInfo};
use crate::simd_ffi::bm25_kern::SiftBm25;

use super::seg_abi::{
    CItemPointerData, CSiftAttrTest, CSiftSegment, SIFT_MAX_FIELDS, SIFT_MAX_TERM_BYTES,
    SIFT_PAGEMASK_WORDS,
};

pub(crate) const SQ_TERM: c_int = 0;
pub(crate) const SQ_PREFIX: c_int = 1;
pub(crate) const SQ_PHRASE: c_int = 5;
pub(crate) const SQ_ALL: c_int = 6;
pub(crate) const SQ_AND: c_int = 7;
pub(crate) const SQ_OR: c_int = 8;
pub(crate) const SQ_NOT: c_int = 9;
pub(crate) const SQ_NOTHING: c_int = 10;

pub(crate) const EN_NOTHING: c_int = 0;
pub(crate) const EN_LEAF: c_int = 1;
pub(crate) const EN_AND: c_int = 2;
pub(crate) const EN_OR: c_int = 3;
pub(crate) const EN_NOT: c_int = 4;
pub(crate) const EN_ALL: c_int = 5;

pub(crate) const SIFT_BIND_SCORE: c_int = 0x01;
pub(crate) const SIFT_BIND_CAPPED: c_int = 0x02;
pub(crate) const SIFT_BIND_NO_READS: c_int = 0x04;
pub(crate) const SIFT_PREFIX_SEP: u8 = 0x1E;
pub(crate) const SIFT_PREFIX_KEY_MAX: usize = SIFT_MAX_TERM_BYTES + 2;
pub(crate) const SIFT_TIDPROBE_NO: c_int = 0;
pub(crate) const WIDE_TOP_MAX: c_int = 64;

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
    pub index: *mut c_void,
    pub dir: *mut c_void,
    pub analyzer: *mut c_void,
    pub nfields: c_int,
    pub mcxt: *mut c_void,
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
    pub mcxt: *mut c_void,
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
    pub mcxt: *mut c_void,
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
    pub mcxt: *mut c_void,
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

#[repr(C)]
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

#[repr(C)]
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

pub(crate) use crate::r3_bm25_ffi::eval_host_rs::*;

#[allow(unused_imports)]
pub(crate) use crate::r3_bm25_ffi::host_ops::eval_ops::{
    r3_eval_call_group_verify, r3_eval_call_next_range, r3_eval_call_page_fn,
    r3_eval_call_page_step, r3_eval_call_verify, r3_eval_count_gate, r3_eval_cs_append,
    r3_eval_dir_bytes, r3_eval_dir_k1_b, r3_eval_dir_nsegs, r3_eval_dir_read, r3_eval_dir_seg,
    r3_eval_index_k1_b, r3_eval_limit_plan_expansions, r3_eval_limit_query_leaves,
    r3_eval_max_expansions, r3_eval_mtab_count, r3_eval_mtab_dump, r3_eval_mtab_inc,
    r3_eval_prefix_budget, r3_eval_query_leaves_err, r3_eval_sr_prefetch_multi,
    r3_eval_vis_filter_page, r3_eval_vis_sb_mask, r3_eval_wbuf_bloom_has, r3_eval_wbuf_finish,
    r3_eval_wbuf_has_field_totals, r3_eval_wbuf_next, r3_eval_wbuf_open,
};
#[allow(unused_imports)]
pub(crate) use crate::r3_bm25_ffi::host_ops::stats::{r3_eval_prefix_stat, r3_eval_tail_stat};

/// Direct Rust call replacing the former `r3_eval_term_hash` C bounce.
///
/// # Safety
/// `term` must point to `len` readable bytes (or `len <= 0`).
#[inline]
pub unsafe fn r3_eval_term_hash(term: *const u8, len: c_int) -> u32 {
    // SAFETY: caller upholds `sift_term_hash` contract.
    unsafe { crate::bm25_engine::analyze::sift_term_hash(term.cast(), len) }
}

/// Direct Rust call replacing the former `r3_eval_tidbridge_block_mask` C bounce.
///
/// # Safety
/// `br`, `sb`, and `out` must be valid pointers for `sift_tidbridge_block_mask`.
#[inline]
pub unsafe fn r3_eval_tidbridge_block_mask(
    br: *const CSiftTidBridge,
    sb: *const CSiftTidBridgeSB,
    block: c_int,
    out: *mut [u64; SIFT_OFFMASK_WORDS],
) {
    // SAFETY: caller upholds `sift_tidbridge_block_mask` contract.
    let _ = unsafe {
        crate::flip7_core_root::tidbridge_probe::sift_tidbridge_block_mask(
            br.cast(),
            sb.cast(),
            block,
            out,
            core::ptr::null_mut(),
        )
    };
}

/// Direct Rust call replacing the former `r3_eval_tidbridge_probe_tid` C bounce.
///
/// # Safety
/// `br` must be a valid `SiftTidBridge` pointer.
#[inline]
pub unsafe fn r3_eval_tidbridge_probe_tid(br: *const CSiftTidBridge, key: u64) -> c_int {
    // SAFETY: caller upholds `sift_tidbridge_probe_tid` contract.
    unsafe {
        crate::flip7_core_root::tidbridge_probe::sift_tidbridge_probe_tid(
            br.cast(),
            key,
            core::ptr::null_mut(),
        ) as c_int
    }
}
