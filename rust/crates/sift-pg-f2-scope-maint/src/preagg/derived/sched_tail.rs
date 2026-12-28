use crate::guard::opt_slice_mut;
use core::ffi::c_int;
use sift_f2_derived::schedule_exec::{
    IdleTailPartMeta, PlanScheduleRunArgs, ScheduleVisitState, clamp_refresh_telemetry,
    classify_live_tail_page, live_tail_part_owns_hw, part_touches_tail, plan_idle_tail_candidates,
    plan_schedule_run, precheck_tail_pinned, reclaim_pct_due, schedule_visit_part,
};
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
pub(crate) struct SiftDerivedSchedulePlanRunArgs<'a0> {
    pub(crate) nparts: c_int,
    pub(crate) split: u64,
    pub(crate) planned: c_int,
    pub(crate) more: bool,
    pub(crate) locked: bool,
    pub(crate) in_parallel: bool,
    pub(crate) unordered: bool,
    pub(crate) has_whole: bool,
    pub(crate) out: &'a0 mut SiftScheduleRunPlanC,
}
pub(crate) fn sift_derived_schedule_plan_run(
    SiftDerivedSchedulePlanRunArgs {
        nparts,
        split,
        planned,
        more,
        locked,
        in_parallel,
        unordered,
        has_whole,
        out,
    }: SiftDerivedSchedulePlanRunArgs<'_>,
) {
    let p = plan_schedule_run(PlanScheduleRunArgs {
        nparts,
        split,
        planned,
        more,
        locked,
        in_parallel,
        unordered,
        has_whole,
    });
    *out = SiftScheduleRunPlanC {
        workers: p.workers,
        derived_state: p.derived_state,
        scheduled: p.scheduled,
        use_sort: p.use_sort,
        pad: 0,
    };
}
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
pub(crate) fn sift_derived_part_touches_tail_rs(
    header_blk: u32,
    stream_tail_blocks: u64,
    extlist_pages: &[u32],

    cut: u32,
) -> bool {
    let pages = extlist_pages;
    part_touches_tail(header_blk, stream_tail_blocks, pages, cut)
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
pub(crate) struct SiftDerivedPlanIdleTailCandsArgs<'a0, 'a1, 'a2> {
    pub(crate) cands: &'a0 [SiftIdleTailCandC],
    pub(crate) ncands: c_int,
    pub(crate) live_part_tail_blocks: u64,
    pub(crate) cut_io: &'a1 mut u32,
    pub(crate) hw: u32,
    pub(crate) min_blocks: u32,
    pub(crate) kept_idx_out: *mut c_int,
    pub(crate) nkept_out: &'a2 mut c_int,
}
pub(crate) unsafe fn sift_derived_plan_idle_tail_cands(
    SiftDerivedPlanIdleTailCandsArgs {
        cands,
        ncands,
        live_part_tail_blocks,
        cut_io,
        hw,
        min_blocks,
        kept_idx_out,
        nkept_out,
    }: SiftDerivedPlanIdleTailCandsArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        let _n = ncands.max(0) as usize;
        let (raw, cur_cut) = (cands, *cut_io);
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
                *dst = idx as i32;
            }
            *nkept_out = plan.kept_indices.len() as i32;
        }
        true
    }
}
pub(crate) fn sift_derived_classify_live_tail_page(
    ptype: u16,
    page_gen: u64,
    skip_gen_from: u64,
    hw: u32,
    dir_blocks: &[u32],

    rec_gens: &[u64],

    rec_idx_out: &mut c_int,
) -> u8 {
    let (db, rg) = (dir_blocks, rec_gens);
    let (action, idx) = classify_live_tail_page(ptype, page_gen, skip_gen_from, hw, db, rg);
    *rec_idx_out = idx as i32;
    action as u8
}
pub(crate) fn sift_derived_live_tail_part_owns_hw(
    ptype: u16,
    hw: u32,
    is_packed: bool,
    is_remote: bool,
    stream_hi: u32,
    header_blk: u32,
    extlist_pages: &[u32],
) -> bool {
    let pages = extlist_pages;
    live_tail_part_owns_hw(
        ptype, hw, is_packed, is_remote, stream_hi, header_blk, pages,
    )
}
pub(crate) struct SiftDerivedPrecheckTailPinnedArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) derived_state: u8,
    pub(crate) dir_blocks: &'a0 [u32],
    pub(crate) rec_gens: &'a1 [u64],
    pub(crate) rec_hdrs: &'a2 [u32],
    pub(crate) nrecs: c_int,
    pub(crate) cut: u32,
    pub(crate) check_idx_out: *mut c_int,
    pub(crate) ncheck_out: &'a3 mut c_int,
}
pub(crate) unsafe fn sift_derived_precheck_tail_pinned(
    SiftDerivedPrecheckTailPinnedArgs {
        derived_state,
        dir_blocks,
        rec_gens,
        rec_hdrs,
        nrecs,
        cut,
        check_idx_out,
        ncheck_out,
    }: SiftDerivedPrecheckTailPinnedArgs<'_, '_, '_, '_>,
) -> bool {
    unsafe {
        let _nr = nrecs.max(0) as usize;
        let (db, rg, rh) = (dir_blocks, rec_gens, rec_hdrs);
        let res = precheck_tail_pinned(derived_state, db, rg, rh, cut);
        let co = opt_slice_mut(check_idx_out, res.check_indices.len());
        for (dst, &idx) in co.iter_mut().zip(res.check_indices.iter()) {
            *dst = idx as i32;
        }
        *ncheck_out = res.check_indices.len() as i32;
        res.already_pinned
    }
}
