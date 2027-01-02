use super::eval_abi::{CSegCurs, CSiftFilterSB, CSiftPlan, CSiftTidBridge, CSiftTidBridgeSB};
use super::kernels::{SiftHit, SiftTopK};
use super::seg_abi::{CSiftAttrTest, CSiftSegment, SIFT_BLK_PAGES, SIFT_BLKS_PER_SB, SIFT_KERN_PAD, SIFT_MAX_FIELDS};
pub(crate) use crate::bm25_kern::SIFT_KERN_SLOTS;
use crate::seg_abi::{OffsetMask, PageMask};
use core::ffi::{c_int, c_void};
pub(crate) use sift_bm25::posting::SIFT_POST_WINDOW;
use sift_pg_core::bm25::simd::SiftGrp;
use std::collections::HashMap;
pub(crate) const BLK_SLOTS: usize = SIFT_BLK_PAGES * SIFT_KERN_SLOTS;
use crate::parallel::Searcher;
pub use sift_bm25::rank_records::{CSiftParHit, CUnit};
pub(crate) use sift_bm25::rank_records::{
    LeafBoundCur, RANK_SEED, SIFT_ATTR_TABLE, SIFT_RM_BATCH_BMW, SIFT_RM_CONJUNCTIVE, SIFT_RM_MAXSCORE_SB,
};
pub(crate) type BlockMask = [OffsetMask; SIFT_BLK_PAGES];
pub use sift_bm25::posting::tf::CGroupBounds as CSiftGroupBounds;
#[derive(Copy, Clone, Debug)]
pub(crate) struct CandIter {
    pub fi: i64,
    pub bi: u32,
    pub sb_hi: u32,
}
use crate::posting_api::RankPosting;
#[derive(Debug)]
pub(crate) struct RkTerm<'p> {
    pub pc: RankPosting<'p>,
    pub sc: Option<RankPosting<'p>>,
    pub gc: RankPosting<'p>,
    pub post_off: u64,
    pub w: f32,
    pub gb: Option<crate::posting::PostingSlice<'p, CSiftGroupBounds>>,
    pub ngb: c_int,
    pub win_max: Vec<u8>,
    pub ubw: f32,
    pub tub: f32,
    pub blk_ub: f32,
    pub present: bool,
    pub eff_bb: [u8; SIFT_BLKS_PER_SB],
    pub located: bool,
    pub sought: bool,
    pub live: bool,
    pub act: bool,
    pub pce: u32,
    pub sce: u32,
    pub g: Option<SiftGrp>,
    pub tf: Vec<u8>,
    pub based: bool,
    pub tf_whole: bool,
    pub nblk_tf: c_int,
    pub all_tf1: bool,
    pub base: [u32; SIFT_BLKS_PER_SB + 1],
}
#[derive(Debug)]
pub(crate) struct UnitStream {
    pub _s: usize,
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
#[derive(Debug, Default)]
pub(crate) struct RankSeg<'p> {
    pub s: usize,
    pub cs: CSegCurs<'p>,
    pub phrase_score: Vec<crate::cursor_ops::CursorLink<'p>>,
    pub phrase_group: Vec<Option<SiftGrp>>,
    pub root: crate::cursor_ops::CursorLink<'p>,
    pub last: i64,
    pub epoch: u32,
    pub lmax: Vec<f32>,
    pub term: Vec<RkTerm<'p>>,
    pub first: Vec<usize>,
    pub ug: Vec<Option<SiftGrp>>,
    pub kidleaf: Vec<c_int>,
    pub kidskip: Vec<bool>,
    pub leaf_kid: Vec<bool>,
    pub inverted: bool,
    pub has_live_bounds: bool,
    pub ordpos: Vec<c_int>,
    pub stream: Option<UnitStream>,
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
            res: [OffsetMask::default(); SIFT_BLK_PAGES],
            tm: [OffsetMask::default(); SIFT_BLK_PAGES],
            tmc: [OffsetMask::default(); SIFT_BLK_PAGES],
            lu: [OffsetMask::default(); SIFT_BLK_PAGES],
            flt: [OffsetMask::default(); SIFT_BLK_PAGES],
            cand: [OffsetMask::default(); SIFT_BLK_PAGES],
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
        *mut *mut sift_abi::handles::Varlena,
    ) -> bool,
>;
#[derive(Debug)]
pub struct RankHandle<'p> {
    pub(crate) search: Option<crate::host::ContextBox<Ranker<'p>>>,
    pub(crate) verification: std::rc::Rc<Verification>,
}
#[derive(Debug)]
pub(crate) struct Verification {
    pub(crate) plan: *mut CSiftPlan,
    pub(crate) segment: core::cell::Cell<c_int>,
}
#[derive(Debug)]
pub enum Units {
    Own(Vec<CUnit>),
    Shared(&'static [CUnit]),
}
impl Ranker<'_> {
    pub(crate) fn units(&self) -> &[CUnit] {
        match &self.units {
            Some(Units::Own(units)) => units,
            Some(Units::Shared(units)) => units,
            None => &[],
        }
    }
    #[inline]
    pub(crate) fn plan_ref(&self) -> &CSiftPlan {
        unsafe { &*self.plan }
    }
    #[inline]
    pub(crate) fn plan_mut(&mut self) -> &mut CSiftPlan {
        unsafe { &mut *self.plan }
    }
}
#[derive(Debug)]
pub struct Ranker<'p> {
    pub plan: *mut CSiftPlan,
    pub(crate) verify: crate::count::Verifier,
    pub tmpcx: *mut sift_abi::HostMemCtx,
    pub(crate) seg: Vec<RankSeg<'p>>,
    /// The units of the search, the best first, once something asked for them.
    pub units: Option<Units>,
    pub windowed: bool,
    pub floor: f32,
    pub deferred: bool,
    pub mode: c_int,
    pub(crate) wk: Box<RankWork>,
    pub leafub: Vec<f32>,
    pub ord: Vec<c_int>,
    pub rest: Vec<f64>,
    pub leaf_has: Vec<bool>,
    pub ubp: Vec<Option<[f32; SIFT_BLKS_PER_SB]>>,
    pub k: i64,
    pub big_k: i64,
    pub hit: Vec<SiftHit>,
    pub hot: HashMap<u64, u64>,
    pub nhit: i64,
    pub pos: i64,
    pub spill_all: bool,
    pub(crate) spill: Option<crate::dispatch::eval::HitSpill>,
    pub spill_ok: bool,
    pub spill_head: Option<SiftHit>,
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
    pub par: Option<Searcher<'static>>,
    pub par_active: bool,
    pub par_seg: bool,
    pub phrpos: *mut crate::phrase_api::CPosCtx<'p>,
    pub(crate) verification: std::rc::Rc<Verification>,
    pub posok: bool,
}
#[inline]
pub(crate) fn sum_margin(nleaves: c_int, x: f32) -> f32 {
    let diff = super::eval_abi::sum_ub_slack(nleaves) - 1.0;
    let factor = if diff > (1.0 / 65536.0) { diff } else { 1.0 / 65536.0 };
    x.abs() * (factor as f32)
}
pub(crate) const RANK_BLOCK_PAGES_MASK: u64 = (1 << SIFT_BLK_PAGES) - 1;

#[inline]
pub(crate) fn block_pages(pages: &[u64], block: usize) -> u64 {
    let first = block * SIFT_BLK_PAGES;
    (pages[first / 64] >> (first % 64)) & RANK_BLOCK_PAGES_MASK
}

#[inline]
pub(crate) fn unit_block_mask(
    u: &CUnit,
    theta: f32,
    fs: Option<&CSiftFilterSB>,
    bsb: Option<&CSiftTidBridgeSB>,
) -> u32 {
    let mut mask = 0u32;
    for b in 0..SIFT_BLKS_PER_SB {
        let present = |pages: &PageMask| block_pages(pages, b) != 0;
        if u.ub[b] > theta && fs.is_none_or(|f| present(&f.pages)) && bsb.is_none_or(|sb| present(&sb.page_mask)) {
            mask |= 1u32 << b;
        }
    }
    mask
}
#[inline]
pub(crate) fn unit_mask_pages(p: &mut CSiftPlan, u: &CUnit, blk_mask: u32, theta: f32, pages: &mut PageMask) -> bool {
    for b in 0..SIFT_BLKS_PER_SB {
        if ((blk_mask >> b) & 1) == 0 {
            let first = b * SIFT_BLK_PAGES;
            if u.ub[b] > 0.0 && u.ub[b] <= theta && block_pages(pages, b) != 0 {
                p.stats.blocks_skipped += 1;
            }
            pages[first / 64] &= !(RANK_BLOCK_PAGES_MASK << (first % 64));
        }
    }
    pages.iter().any(|&word| word != 0)
}
pub(crate) use crate::dispatch::eval::rank_bridge_intersect_pages;
pub(crate) use crate::dispatch::eval::{
    rank_budget_check, rank_hitspill_begin, rank_limit_batch_leaves, rank_limit_batch_units, rank_test_mode,
    rank_visit_phase, rank_work_mem_kb,
};
pub(crate) use crate::dispatch::stats::rank_note_stream;
pub(crate) use crate::dispatch::stats::rank_stat_inc;
pub(crate) use crate::rank_direct::*;
#[inline]
pub(crate) fn rank_group_bound(t: &RkTerm<'_>, i: c_int) -> CSiftGroupBounds {
    match &t.gb {
        Some(groups) => groups[i as usize],
        None => t.pc.window_bound(i as u32),
    }
}
#[inline]
pub(crate) fn term_blk_bounds(
    seg: &mut CSiftSegment,
    has_live_bounds: bool,
    post_off: u64,
    gid: u32,
    disk: &[u8; SIFT_BLKS_PER_SB],
) -> [u8; SIFT_BLKS_PER_SB] {
    if has_live_bounds && post_off != u64::MAX {
        return rank_apply_live_bounds(seg, post_off, gid, disk).unwrap_or(*disk);
    }
    *disk
}
pub(crate) fn rank_theta_rs(r: &Ranker<'_>, tk: &SiftTopK) -> f32 {
    // SAFETY: `tk` is a live reference.
    let theta = unsafe { super::kernels::sift_kern_topk_theta(tk) };
    match r.par {
        Some(par) if r.par_active && par.board().theta() > theta => par.board().theta(),
        _ => theta,
    }
}
#[inline]
pub fn rank_bridge_block_mask(br: &CSiftTidBridge, bsb: &CSiftTidBridgeSB, b: c_int, out: &mut BlockMask) -> u64 {
    unsafe {
        sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_block_mask(
            core::ptr::from_ref(br).cast(),
            core::ptr::from_ref(bsb).cast(),
            b,
            core::ptr::from_mut(out).cast(),
            core::ptr::null_mut(),
        )
    }
}
