//! Shared Rust ranker state types and zero-longjmp host callbacks for
//! `r3_bm25_ffi::{rank_bounds,rank_core,rank_stream,rank_search}`
//! (replaces `bounds.c`, `rank/rank.c`, `rank/search.c`, `rank/stream.c`).

use crate::r3_bm25_ffi::status::status_ok;
use core::ffi::{c_int, c_void};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use std::collections::HashMap;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_simd::SiftGrp;

use super::eval_abi::{
    CSegCurs, CSiftFilter, CSiftFilterSB, CSiftPlan, CSiftTidBridge, CSiftTidBridgeSB,
};
use super::kernels::{SiftHit, SiftTopK};
use super::seg_abi::{
    CSiftAttrTest, CSiftSegment, SIFT_BLK_PAGES, SIFT_BLKS_PER_SB, SIFT_KERN_PAD, SIFT_MAX_FIELDS,
};

pub(crate) const SIFT_POST_WINDOW: u32 = 8;
pub(crate) const SIFT_KERN_SLOTS: usize = SIFT_OFFMASK_WORDS * 64;
pub(crate) const BLK_SLOTS: usize = SIFT_BLK_PAGES * SIFT_KERN_SLOTS;
pub(crate) const SIFT_ATTR_TABLE: usize = 16384;
pub(crate) const RANK_SEED: usize = 32;
pub(crate) const SIFT_RM_BATCH_BMW: c_int = 0;
pub(crate) const SIFT_RM_MAXSCORE_SB: c_int = 1;
pub(crate) const SIFT_RM_CONJUNCTIVE: c_int = 2;

pub(crate) type BlockMask = [[u64; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES];

/// C-ABI mirror of `SiftGroupBounds` in `src/bm25/posting/posting.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGroupBounds {
    pub gid: u32,
    pub bound: u8,
    pub blk_bound: [u8; SIFT_BLKS_PER_SB],
}

/// C-ABI mirror of `SiftParHit` in `src/bm25/parallel.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftParHit {
    pub key: u64,
    pub root: u64,
    pub score: f32,
}

/// C-ABI mirror of `Unit` (stored in DSA shared memory for parallel scans).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CUnit {
    pub seg: c_int,
    pub gid: u32,
    pub maxub: f32,
    pub nblk: c_int,
    pub ub: [f32; SIFT_BLKS_PER_SB],
}

#[derive(Copy, Clone, Debug)]
pub(crate) struct CandIter {
    pub flt: *const CSiftFilter,
    pub br: *const CSiftTidBridge,
    pub fi: i64,
    pub bi: u32,
    pub sb_hi: u32,
}

#[derive(Debug)]
pub(crate) struct RkTerm {
    pub pc: *mut c_void,
    pub sc: *mut c_void,
    pub gc: *mut c_void,
    pub post_off: u64,
    pub w: f32,
    pub gb: *const CSiftGroupBounds,
    pub ngb: c_int,
    pub win_max: Vec<u8>,
    pub ubw: f32,
    pub tub: f32,
    pub blk_ub: f32,
    pub bb: *const CSiftGroupBounds,
    pub eff_bb: [u8; SIFT_BLKS_PER_SB],
    pub located: bool,
    pub sought: bool,
    pub live: bool,
    pub act: bool,
    pub pce: u32,
    pub sce: u32,
    pub g: *const SiftGrp,
    pub tf: Vec<u8>,
    pub based: bool,
    pub tf_whole: bool,
    pub nblk_tf: c_int,
    pub all_tf1: bool,
    pub base: [u32; SIFT_BLKS_PER_SB + 1],
}

impl Default for RkTerm {
    fn default() -> Self {
        Self {
            pc: core::ptr::null_mut(),
            sc: core::ptr::null_mut(),
            gc: core::ptr::null_mut(),
            post_off: u64::MAX,
            w: 0.0,
            gb: core::ptr::null(),
            ngb: 0,
            win_max: Vec::new(),
            ubw: 0.0,
            tub: 0.0,
            blk_ub: 0.0,
            bb: core::ptr::null(),
            eff_bb: [0; SIFT_BLKS_PER_SB],
            located: false,
            sought: false,
            live: false,
            act: false,
            pce: 0,
            sce: 0,
            g: core::ptr::null(),
            tf: Vec::new(),
            based: false,
            tf_whole: false,
            nblk_tf: 0,
            all_tf1: false,
            base: [0; SIFT_BLKS_PER_SB + 1],
        }
    }
}

#[derive(Debug)]
pub(crate) struct LeafBoundCur {
    pub leaf: usize,
    pub lmax: f32,
    pub first_term: usize,
    pub nterms: usize,
    pub tpos: Vec<c_int>,
    pub cur_gid: u32,
}

#[derive(Debug)]
pub(crate) struct UnitStream {
    #[allow(dead_code)]
    pub s: usize,
    pub seed: Vec<(c_int, u32)>,
    pub seed_i: usize,
    pub cur: Vec<LeafBoundCur>,
    pub pivot: usize,
    pub below: f64,
    pub req: Vec<usize>,
    pub exhausted: bool,
    pub dead: bool,
    pub seg_ub: f32,
    pub seg_ub_d: f64,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub cand: CandIter,
}

#[derive(Debug)]
pub(crate) struct RankSeg {
    #[allow(dead_code)]
    pub s: usize,
    pub cs: CSegCurs,
    pub phrase_score: Vec<*mut c_void>,
    pub phrase_group: Vec<*const SiftGrp>,
    pub root: *mut c_void,
    pub last: i64,
    pub epoch: u32,
    pub lmax: Vec<f32>,
    pub term: Vec<RkTerm>,
    pub first: Vec<usize>,
    pub ug: Vec<*const SiftGrp>,
    pub kidleaf: Vec<c_int>,
    pub kidskip: Vec<bool>,
    pub leaf_kid: Vec<bool>,
    pub inverted: bool,
    pub has_live_bounds: bool,
    pub ordpos: Vec<c_int>,
    pub stream: Option<UnitStream>,
}

impl Default for RankSeg {
    fn default() -> Self {
        Self {
            s: 0,
            cs: CSegCurs {
                posting: core::ptr::null_mut(),
                ops: core::ptr::null_mut(),
                leafpc: core::ptr::null_mut(),
                leafor: core::ptr::null_mut(),
            },
            phrase_score: Vec::new(),
            phrase_group: Vec::new(),
            root: core::ptr::null_mut(),
            last: -1,
            epoch: 0,
            lmax: Vec::new(),
            term: Vec::new(),
            first: Vec::new(),
            ug: Vec::new(),
            kidleaf: Vec::new(),
            kidskip: Vec::new(),
            leaf_kid: Vec::new(),
            inverted: false,
            has_live_bounds: false,
            ordpos: Vec::new(),
            stream: None,
        }
    }
}

#[repr(C, align(64))]
#[derive(Debug)]
pub(crate) struct AlignedF32Block(pub [f32; BLK_SLOTS]);

#[repr(C, align(64))]
#[derive(Debug)]
pub(crate) struct RankWork {
    pub scores: [f32; BLK_SLOTS],
    pub knorm: [f32; BLK_SLOTS],
    pub leafbuf: [f32; BLK_SLOTS],
    pub tmp: [f32; BLK_SLOTS],
    pub vals: [f32; BLK_SLOTS],
    pub part: [f32; BLK_SLOTS],
    pub slot: [u16; BLK_SLOTS],
    pub res: BlockMask,
    pub tm: BlockMask,
    pub tmc: BlockMask,
    pub lu: BlockMask,
    pub flt: BlockMask,
    pub cand: BlockMask,
    pub blk_tf: [u8; BLK_SLOTS + SIFT_KERN_PAD],
    pub zero: [u16; SIFT_KERN_SLOTS],
    pub attab: [u8; SIFT_ATTR_TABLE + 1 + SIFT_KERN_PAD],
    pub fknorm: [Option<Box<AlignedF32Block>>; SIFT_MAX_FIELDS],
    pub lknorm: [*const f32; SIFT_MAX_FIELDS],
    pub dl: [*const u16; SIFT_BLK_PAGES],
    pub attab_test: *const CSiftAttrTest,
    pub attab_base: i64,
    pub attab_unk: u64,
}

impl RankWork {
    pub(crate) fn new_boxed() -> Box<Self> {
        Box::new(Self {
            scores: [0.0; BLK_SLOTS],
            knorm: [0.0; BLK_SLOTS],
            leafbuf: [0.0; BLK_SLOTS],
            tmp: [0.0; BLK_SLOTS],
            vals: [0.0; BLK_SLOTS],
            part: [0.0; BLK_SLOTS],
            slot: [0; BLK_SLOTS],
            res: [[0; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES],
            tm: [[0; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES],
            tmc: [[0; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES],
            lu: [[0; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES],
            flt: [[0; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES],
            cand: [[0; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES],
            blk_tf: [0; BLK_SLOTS + SIFT_KERN_PAD],
            zero: [0; SIFT_KERN_SLOTS],
            attab: [0; SIFT_ATTR_TABLE + 1 + SIFT_KERN_PAD],
            fknorm: core::array::from_fn(|_| None),
            lknorm: [core::ptr::null(); SIFT_MAX_FIELDS],
            dl: [core::ptr::null(); SIFT_BLK_PAGES],
            attab_test: core::ptr::null(),
            attab_base: 0,
            attab_unk: 0,
        })
    }
}

pub(crate) type VerifyFn = Option<
    unsafe extern "C" fn(
        *mut c_void,
        *mut super::seg_abi::CItemPointerData,
        bool,
        *mut *mut c_void,
    ) -> bool,
>;

#[derive(Debug)]
pub struct Ranker {
    pub plan: *mut CSiftPlan,
    pub verify: VerifyFn,
    pub arg: *mut c_void,
    pub tmpcx: *mut c_void,
    pub(crate) seg: Vec<RankSeg>,
    pub unit_own: Vec<CUnit>,
    pub unit_ptr: *mut CUnit,
    pub nunit: i64,
    pub units_built: bool,
    pub windowed: bool,
    pub floor: f32,
    pub deferred: bool,
    pub mode: c_int,
    pub by_maxub: bool,
    pub(crate) wk: Box<RankWork>,
    pub leafub: Vec<f32>,
    pub ord: Vec<c_int>,
    pub rest: Vec<f64>,
    pub k: i64,
    pub big_k: i64,
    pub hit: Vec<SiftHit>,
    pub hot: HashMap<u64, u64>,
    pub nhit: i64,
    pub pos: i64,
    pub spill_all: bool,
    pub spill: *mut c_void,
    pub spill_ok: bool,
    pub spill_ready: bool,
    pub spill_head: SiftHit,
    pub searched: bool,
    pub fb_read0: i64,
    pub fb_kept0: i64,
    pub dropping: bool,
    pub fb_read: i64,
    pub fb_kept: i64,
    pub fb_want: i64,
    pub complete: bool,
    pub ties: bool,
    pub group_floor: *mut f32,
    pub par: *mut c_void,
    pub par_active: bool,
    pub par_seg: bool,
    pub phrpos: *mut c_void,
    pub verify_seg: c_int,
    pub posok: bool,
}

#[inline]
pub(crate) fn sum_margin(nleaves: c_int, x: f32) -> f32 {
    let diff = super::eval_abi::sum_ub_slack(nleaves) - 1.0;
    let factor = if diff > (1.0 / 65536.0) {
        diff
    } else {
        1.0 / 65536.0
    };
    x.abs() * (factor as f32)
}

#[inline]
pub(crate) fn unit_block_mask(
    u: &CUnit,
    theta: f32,
    fs: *const CSiftFilterSB,
    bsb: *const CSiftTidBridgeSB,
) -> u32 {
    let mut mask = 0u32;
    for b in 0..SIFT_BLKS_PER_SB {
        if u.ub[b] <= theta {
            continue;
        }
        // SAFETY: `fs` and `bsb` are valid when non-null.
        let fs_ok = fs.is_null()
            || unsafe { (((*fs).pages[b / 4] >> ((b % 4) * SIFT_BLK_PAGES)) & 0xffff) != 0 };
        let bsb_ok = bsb.is_null()
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            || unsafe { (((*bsb).page_mask[b / 4] >> ((b % 4) * SIFT_BLK_PAGES)) & 0xffff) != 0 };
        if fs_ok && bsb_ok {
            mask |= 1u32 << b;
        }
    }
    mask
}

#[inline]
pub(crate) fn unit_mask_pages(
    p: &mut CSiftPlan,
    u: &CUnit,
    blk_mask: u32,
    theta: f32,
    pages: &mut [u64; 4],
) -> bool {
    for b in 0..SIFT_BLKS_PER_SB {
        if ((blk_mask >> b) & 1) == 0 {
            let shift = (b % 4) * 16;
            if u.ub[b] > 0.0 && u.ub[b] <= theta && ((pages[b / 4] >> shift) & 0xffff) != 0 {
                p.stats.blocks_skipped += 1;
            }
            pages[b / 4] &= !(0xffffu64 << shift);
        }
    }
    (pages[0] | pages[1] | pages[2] | pages[3]) != 0
}

pub(crate) use crate::r3_bm25_ffi::rank_host_rs::*;

#[allow(unused_imports)]
pub(crate) use crate::r3_bm25_ffi::host_ops::eval_ops::{
    r3_rank_bridge_intersect_pages, r3_rank_budget_check, r3_rank_cur_reset_ops,
    r3_rank_cur_rewind_list, r3_rank_hitspill_begin, r3_rank_hitspill_end, r3_rank_hitspill_finish,
    r3_rank_hitspill_next_pair, r3_rank_hitspill_put, r3_rank_limit_batch_leaves,
    r3_rank_limit_batch_units, r3_rank_test_mode, r3_rank_visit_phase, r3_rank_work_mem_kb,
};
#[allow(unused_imports)]
pub(crate) use crate::r3_bm25_ffi::host_ops::stats::{r3_rank_note_stream, r3_rank_stat_inc};

#[inline]
pub(crate) unsafe fn rank_group_bound(
    t: &RkTerm,
    i: c_int,
    err: *mut SiftErrBuf,
) -> Result<*const CSiftGroupBounds, SiftStatus> {
    if !t.gb.is_null() {
        // SAFETY: `i < t.ngb`.
        return Ok(unsafe { t.gb.add(i as usize) });
    }
    let mut b: *const CSiftGroupBounds = core::ptr::null();
    // SAFETY: `t.pc` is valid.
    status_ok(unsafe { r3_rank_post_window_bound(t.pc, i as u32, &raw mut b, err) })?;
    Ok(b)
}

#[inline]
pub(crate) unsafe fn term_blk_bounds(
    seg: *mut CSiftSegment,
    has_live_bounds: bool,
    post_off: u64,
    gid: u32,
    disk: &[u8; SIFT_BLKS_PER_SB],
) -> [u8; SIFT_BLKS_PER_SB] {
    if has_live_bounds && post_off != u64::MAX {
        let mut eff = [0u8; SIFT_BLKS_PER_SB];
        // SAFETY: `seg`, `disk`, and `eff` are valid.
        if unsafe { r3_rank_apply_live_bounds(seg, post_off, gid, disk.as_ptr(), eff.as_mut_ptr()) }
        {
            return eff;
        }
    }
    *disk
}

pub(crate) fn rank_theta_rs(r: &Ranker, tk: &SiftTopK) -> f32 {
    // SAFETY: `tk` is valid.
    let theta = unsafe { super::kernels::sift_kern_topk_theta(tk) };
    if r.par_active {
        // SAFETY: `r.par` is valid while `par_active`.
        let pt = unsafe { r3_rank_par_theta(r.par) };
        if pt > theta { pt } else { theta }
    } else {
        theta
    }
}

/// Direct Rust calls replacing the former `rank_host.c` pure C bounces.
///
/// # Safety
/// Caller upholds the underlying `sift-ffi` function's pointer contracts.
#[inline]
pub unsafe fn r3_rank_cur_or_kids(c: *mut c_void, nk: *mut c_int) -> *mut *mut c_void {
    // SAFETY: caller upholds `sift_cur_or_kids` contract.
    unsafe { crate::flip1_bm25::bitmap_api::sift_cur_or_kids(c.cast(), nk).cast() }
}

/// # Safety
/// `buf` must be valid for `len` bytes.
#[inline]
pub unsafe fn r3_rank_popcount_bytes(buf: *const u8, len: usize) -> u32 {
    // SAFETY: caller upholds `sift_popcount` contract.
    unsafe { crate::flip1_bm25::chunk::sift_popcount(buf, len) as u32 }
}

/// # Safety
/// `dst`, `a`, `b` must be valid for `npages * SIFT_OFFMASK_WORDS` words.
#[inline]
pub unsafe fn r3_rank_offmask_and(dst: *mut u64, a: *const u64, b: *const u64, npages: c_int) {
    // SAFETY: caller upholds `sift_offmask_and` contract.
    unsafe { crate::flip1_bm25::chunk::sift_offmask_and(dst, a, b, npages as usize) }
}

/// # Safety
/// `dst`, `a`, `b` must be valid for `npages * SIFT_OFFMASK_WORDS` words.
#[inline]
pub unsafe fn r3_rank_offmask_or(dst: *mut u64, a: *const u64, b: *const u64, npages: c_int) {
    // SAFETY: caller upholds `sift_offmask_or` contract.
    unsafe { crate::flip1_bm25::chunk::sift_offmask_or(dst, a, b, npages as usize) }
}

/// # Safety
/// `f` must be a valid `SiftFilter` pointer.
#[inline]
pub unsafe fn r3_rank_filter_sb(f: *const CSiftFilter, gid: u32) -> *const CSiftFilterSB {
    // SAFETY: caller upholds `sift_filter_sb` contract.
    unsafe { crate::flip7_core_root::filter::sift_filter_sb(f.cast(), gid).cast() }
}

/// # Safety
/// `f` must be a valid `SiftFilter` pointer.
#[inline]
pub unsafe fn r3_rank_filter_has(f: *const CSiftFilter, key: u64) -> bool {
    // SAFETY: caller upholds `sift_filter_has` contract.
    unsafe { crate::flip7_core_root::filter::sift_filter_has(f.cast(), key) }
}

/// # Safety
/// `f`, `fs`, and `out` must be valid pointers.
#[inline]
pub unsafe fn r3_rank_filter_block(
    f: *const CSiftFilter,
    fs: *const CSiftFilterSB,
    b: c_int,
    out: *mut BlockMask,
) {
    // SAFETY: caller upholds `sift_filter_block` contract.
    unsafe { crate::flip7_core_root::filter::sift_filter_block(f.cast(), fs.cast(), b, out.cast()) }
}

/// # Safety
/// `br` must be a valid `SiftTidBridge` pointer.
#[inline]
pub unsafe fn r3_rank_bridge_probe_sb(
    br: *const CSiftTidBridge,
    gid: u32,
) -> *const CSiftTidBridgeSB {
    // SAFETY: caller upholds `sift_tidbridge_probe_sb` contract.
    unsafe {
        crate::flip7_core_root::tidbridge_probe::sift_tidbridge_probe_sb(br.cast(), gid).cast()
    }
}

/// # Safety
/// `br`, `bsb`, and `out` must be valid pointers.
#[inline]
pub unsafe fn r3_rank_bridge_block_mask(
    br: *const CSiftTidBridge,
    bsb: *const CSiftTidBridgeSB,
    b: c_int,
    out: *mut BlockMask,
) -> u64 {
    // SAFETY: caller upholds `sift_tidbridge_block_mask` contract.
    unsafe {
        crate::flip7_core_root::tidbridge_probe::sift_tidbridge_block_mask(
            br.cast(),
            bsb.cast(),
            b,
            out.cast(),
            core::ptr::null_mut(),
        )
    }
}
