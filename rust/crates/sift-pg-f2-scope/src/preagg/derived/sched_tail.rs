use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::c_int;
use sift_f2_derived::schedule_exec::{
    IdleTailPartMeta, ScheduleVisitState, clamp_refresh_telemetry, classify_live_tail_page,
    compute_span_cut, live_tail_part_owns_hw, part_touches_tail, plan_idle_tail_candidates,
    plan_schedule_run, precheck_tail_pinned, reclaim_pct_due, record_order_cmp,
    schedule_skip_level0, schedule_visit_part, tail_attempt_budget_ok, tail_attempt_write_pages,
    tail_cut_precheck,
};
pub(crate) extern "C" fn sift_derived_record_order_cmp(
    ak: u64,
    gran_a: u32,
    bk: u64,
    gran_b: u32,
) -> c_int {
    record_order_cmp(ak, gran_a, bk, gran_b)
}
pub(crate) fn sift_derived_schedule_skip_level0(level: u8, nrows: u64, flags: u32) -> bool {
    schedule_skip_level0(level, nrows, flags)
}
/// C-ABI mirror of [`ScheduleVisitState`] for `visit_parts` (`schedule.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScheduleVisitStateC {
    pub limit: u64,
    pub consumed: u64,
    pub split: u64,
    pub rows: u64,
    pub last: u64,
    pub visits: u64,
    pub total: u64,
    pub nparts: c_int,
    pub unordered: bool,
    pub dispatch: bool,
    pub pad: [u8; 2],
}
impl SiftScheduleVisitStateC {
    fn to_state(self) -> ScheduleVisitState {
        ScheduleVisitState {
            limit: self.limit,
            consumed: self.consumed,
            split: self.split,
            rows: self.rows,
            last: self.last,
            visits: self.visits,
            total: self.total,
            nparts: self.nparts,
            unordered: self.unordered,
            dispatch: self.dispatch,
        }
    }
    fn apply_state(&mut self, s: ScheduleVisitState) {
        self.consumed = s.consumed;
        self.split = s.split;
        self.rows = s.rows;
        self.last = s.last;
        self.visits = s.visits;
        self.total = s.total;
        self.nparts = s.nparts;
        self.unordered = s.unordered;
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_derived_schedule_visit_part(
    st: &mut SiftScheduleVisitStateC,
    part_gen: u64,
    nrows: u64,
    nbytes: u64,
    ngranules: u32,
    dv_blk: u32,
    sort_key_out: *mut u64,
) -> u8 {
    let c = &mut *st;
    let mut s = c.to_state();
    let res = schedule_visit_part(&mut s, part_gen, nrows, nbytes, ngranules, dv_blk);
    c.apply_state(s);
    unsafe {
        if let Some(sk) = sort_key_out.as_mut() {
            *sk = res.sort_key;
        }
    }
    res.action as u8
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScheduleRunPlanC {
    pub workers: c_int,
    pub derived_state: u8,
    pub scheduled: bool,
    pub use_sort: bool,
    pub pad: u8,
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_derived_schedule_plan_run(
    nparts: c_int,
    split: u64,
    planned: c_int,
    more: bool,
    locked: bool,
    in_parallel: bool,
    unordered: bool,
    has_whole: bool,
    out: &mut SiftScheduleRunPlanC,
) {
    let p = plan_schedule_run(
        nparts,
        split,
        planned,
        more,
        locked,
        in_parallel,
        unordered,
        has_whole,
    );
    *out = SiftScheduleRunPlanC {
        workers: p.workers,
        derived_state: p.derived_state,
        scheduled: p.scheduled,
        use_sort: p.use_sort,
        pad: 0,
    };
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_derived_clamp_telemetry(
    candidate_granules: u64,
    decoded_granules: u64,
    plan_defer: u16,
    extra_defer: u16,
    cg_out: &mut u32,
    dg_out: &mut u32,
    defer_out: &mut u16,
) {
    let t = clamp_refresh_telemetry(
        candidate_granules,
        decoded_granules,
        plan_defer,
        extra_defer,
    );
    *cg_out = t.candidate_granules;
    *dg_out = t.decoded_granules;
    *defer_out = t.defer_reasons;
}
pub(crate) unsafe fn sift_derived_part_touches_tail_rs(
    header_blk: u32,
    stream_tail_blocks: u64,
    extlist_pages: *const u32,
    nextlist_pages: c_int,
    cut: u32,
) -> bool {
    let pages = unsafe { opt_slice(extlist_pages, nextlist_pages.max(0) as usize) };
    part_touches_tail(header_blk, stream_tail_blocks, pages, cut)
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_derived_tail_cut_precheck(
    available: u64,
    eff_hw: u32,
    nblocks: u32,
    has_top: bool,
    min_blocks: u64,
    shrink_free_pct: u64,
    pieces_pct: u64,
) -> bool {
    tail_cut_precheck(
        available,
        eff_hw,
        nblocks,
        has_top,
        min_blocks,
        shrink_free_pct,
        pieces_pct,
    )
}
pub(crate) fn sift_derived_compute_span_cut(
    hw: u32,
    reusable: u64,
    min_blocks: u64,
    move_blocks: u64,
) -> u32 {
    compute_span_cut(hw, reusable, min_blocks, move_blocks)
}
pub(crate) fn sift_derived_reclaim_pct_due(
    blocks: u64,
    nblocks: u32,
    min_blocks: u64,
    pct: u64,
) -> bool {
    reclaim_pct_due(blocks, nblocks, min_blocks, pct)
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftIdleTailCandC {
    pub part_gen: u64,
    pub hi_block: u32,
    pub is_immovable: bool,
    pub is_live_part: bool,
    pub pad: [u8; 2],
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_derived_plan_idle_tail_cands(
    cands: *const SiftIdleTailCandC,
    ncands: c_int,
    live_part_tail_blocks: u64,
    cut_io: &mut u32,
    hw: u32,
    min_blocks: u32,
    kept_idx_out: *mut c_int,
    nkept_out: &mut c_int,
) -> bool {
    unsafe {
        let n = ncands.max(0) as usize;
        let (raw, cur_cut) = (opt_slice(cands, n), *cut_io);
        let metas: Vec<IdleTailPartMeta> = raw
            .iter()
            .map(|c| IdleTailPartMeta {
                part_gen: c.part_gen,
                hi_block: c.hi_block,
                is_immovable: c.is_immovable,
                is_live_part: c.is_live_part,
            })
            .collect();
        let Some(plan) =
            plan_idle_tail_candidates(&metas, live_part_tail_blocks, cur_cut, hw, min_blocks)
        else {
            return false;
        };
        {
            *cut_io = plan.cut;
            let ko = opt_slice_mut(kept_idx_out, plan.kept_indices.len());
            for (dst, &idx) in ko.iter_mut().zip(plan.kept_indices.iter()) {
                *dst = idx as c_int;
            }
            *nkept_out = plan.kept_indices.len() as c_int;
        }
        true
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) extern "C" fn sift_derived_tail_attempt_budget_ok(
    want_meta: u32,
    meta_slab: u32,
    hw: u32,
    cut: u32,
    min_blocks: u32,
    want_data: u64,
    reusable: u64,
) -> bool {
    tail_attempt_budget_ok(
        want_meta, meta_slab, hw, cut, min_blocks, want_data, reusable,
    )
}
pub(crate) fn sift_derived_tail_attempt_write_pages(
    want_data: u64,
    nparts: c_int,
    dir_meta: u32,
) -> u64 {
    tail_attempt_write_pages(want_data, nparts, dir_meta)
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_derived_classify_live_tail_page(
    ptype: u16,
    page_gen: u64,
    skip_gen_from: u64,
    hw: u32,
    dir_blocks: *const u32,
    ndir: c_int,
    rec_gens: *const u64,
    nrecs: c_int,
    rec_idx_out: &mut c_int,
) -> u8 {
    let (db, rg) = unsafe {
        (
            opt_slice(dir_blocks, ndir.max(0) as usize),
            opt_slice(rec_gens, nrecs.max(0) as usize),
        )
    };
    let (action, idx) = classify_live_tail_page(ptype, page_gen, skip_gen_from, hw, db, rg);
    *rec_idx_out = idx as c_int;
    action as u8
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_derived_live_tail_part_owns_hw(
    ptype: u16,
    hw: u32,
    is_packed: bool,
    is_remote: bool,
    stream_hi: u32,
    header_blk: u32,
    extlist_pages: *const u32,
    nextlist_pages: c_int,
) -> bool {
    let pages = unsafe { opt_slice(extlist_pages, nextlist_pages.max(0) as usize) };
    live_tail_part_owns_hw(
        ptype, hw, is_packed, is_remote, stream_hi, header_blk, pages,
    )
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_derived_precheck_tail_pinned(
    derived_state: u8,
    dir_blocks: *const u32,
    ndir: c_int,
    rec_gens: *const u64,
    rec_hdrs: *const u32,
    nrecs: c_int,
    cut: u32,
    check_idx_out: *mut c_int,
    ncheck_out: &mut c_int,
) -> bool {
    unsafe {
        let nr = nrecs.max(0) as usize;
        let (db, rg, rh) = (
            opt_slice(dir_blocks, ndir.max(0) as usize),
            opt_slice(rec_gens, nr),
            opt_slice(rec_hdrs, nr),
        );
        let res = precheck_tail_pinned(derived_state, db, rg, rh, cut);
        let co = opt_slice_mut(check_idx_out, res.check_indices.len());
        for (dst, &idx) in co.iter_mut().zip(res.check_indices.iter()) {
            *dst = idx as c_int;
        }
        *ncheck_out = res.check_indices.len() as c_int;
        res.already_pinned
    }
}
