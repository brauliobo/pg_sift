use crate::f2::consts::{
    F2C_PV_CMP_ADD_GROUP_EX, F2C_PV_CMP_ATTACH_L2, F2C_PV_CMP_EPOCH_END, F2C_PV_CMP_EPOCH_ORDERED,
    F2C_PV_CMP_MATCH_HOSTS, F2C_PV_CMP_PLAN_ALL_CUT, F2C_PV_CMP_PLAN_GROUPS, F2C_PV_CMP_PLAN_OVERLAP,
    F2C_PV_CMP_PLAN_STRAYS, F2C_PV_CMP_STRAYS_OF,
};
use crate::f2::storage::abi::SiftPartDesc;
use crate::f2::storage::compact::core::{sift_compact_l0_due, sift_compact_l1_due};
use sift_pg_base::pg::{McxtOps, McxtRef, PgSlice, PgVec};

use crate::guard::opt_slice;

use crate::f2::storage::compact::runner::pg_leaves::sift_r3_compact_group_joinable_try;
use crate::storage::abi::structs::{CSiftCompactCut, CSiftPartDesc};
use crate::storage::build::compact_hooks::{CompactRanges, ranges_overlap};
use crate::storage::compact::runner::pg_try::{CSiftCompactChain, CSiftCompactGroup};
use sift_abi::HostRel;
use sift_abi::format::{SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1};
use sift_f2_compact::epoch::{CompactCut, EpochKind};
use sift_f2_compact::plan::{
    CompactChain, CompactGroup, CompactMode, CompactPolicy, compact_candidates, plan_compact_all_with_hooks,
    plan_compact_with_hooks,
};
use sift_f2_compact::strays::{PlanHooks, PlanPhase};
use sift_f2_manifest::SiftPartDesc as ManifestPartDesc;
use sift_host::SiftError;
use sift_pg_base::pg::externs::sift_dead_rewrite_pct;
use sift_pg_base::pg::xact;
#[inline]
pub fn sift_part_has_time(d: &SiftPartDesc, slot: usize) -> bool {
    let flag = if slot == 0 { SIFT_PART_FLAG_HAS_TIME0 } else { SIFT_PART_FLAG_HAS_TIME1 };
    (u32::from(d.flags) & flag) != 0 && d.time_min[slot] <= d.time_max[slot]
}
fn to_manifest_desc(d: &CSiftPartDesc) -> ManifestPartDesc {
    ManifestPartDesc {
        part_gen: d.part_gen,
        level: d.level,
        ext_flags: d.ext_flags,
        flags: d.flags,
        header_blk: d.header_blk,
        dv_blk: d.dv_blk,
        dv_nblocks: d.dv_nblocks,
        dv_gen: d.dv_gen,
        min_xid: d.min_xid,
        max_xid: d.max_xid,
        dv_max_xid: d.dv_max_xid,
        nrows: d.nrows,
        ndead: d.ndead,
        nbytes: d.nbytes,
        key_lo: d.key_lo,
        key_hi: d.key_hi,
        time_min: d.time_min,
        time_max: d.time_max,
        tid_min: d.tid_min,
        tid_max: d.tid_max,
        col_delta_blk: d.col_delta_blk,
        col_delta_nblocks: d.col_delta_nblocks,
        col_delta_gen: d.col_delta_gen,
        ngranules: d.ngranules,
        section_flags: d.section_flags,
        dv_nrows: d.dv_nrows,
        dv_time_min: d.dv_time_min,
        dv_time_max: d.dv_time_max,
        variant_exact_mask: d.variant_exact_mask,
        member_min: d.member_min,
        member_max: d.member_max,
        member_bloom: d.member_bloom,
    }
}
fn to_compact_cut(c: &CSiftCompactCut) -> CompactCut {
    CompactCut {
        slot: c.slot.max(0) as usize,
        at: c.at,
        tier: c.tier,
        epoch_kind: EpochKind::from_code(c.epoch_kind as u32),
        epoch_mult: c.epoch_mult,
        time_unit: c.time_unit,
    }
}
fn to_compact_mode(m: i32) -> CompactMode {
    match m {
        1 => CompactMode::Autovacuum,
        2 => CompactMode::Light,
        3 => CompactMode::Background,
        _ => CompactMode::Foreground,
    }
}
fn to_compact_chain(ch: &CSiftCompactChain, fold_gens: &[u64], dead_pct: u64, allow_reorder: bool) -> CompactChain {
    CompactChain {
        policy: CompactPolicy {
            l0_threshold: ch.policy.l0_threshold,
            dead_scale: ch.policy.dead_scale,
            dead_rewrite_pct: dead_pct,
        },
        fold_gens: fold_gens.to_vec(),
        dirty_time: ch.dirty_time,
        l0_crowded: ch.l0_crowded,
        defer_l2_tiered: ch.defer_l2_tiered,
        rewrite_dead: ch.rewrite_dead,
        keep_dead: ch.keep_dead,
        mode: to_compact_mode(ch.mode),
        allow_overlap_reorder: allow_reorder,
    }
}
struct PgPlanHooks<'a> {
    c_parts: &'a [CSiftPartDesc],
    ranges: Option<CompactRanges<'a>>,
    rel: Option<&'a HostRel>,
    part_id: u64,
    dead_pct: u64,
    allow_reorder: bool,
}
impl PlanHooks for PgPlanHooks<'_> {
    fn has_ranges(&self) -> bool {
        self.ranges.is_some()
    }
    fn ranges_overlap(&mut self, a: usize, b: usize, pruning: bool) -> Result<bool, SiftError> {
        unsafe { ranges_overlap(self.ranges.as_mut(), a, b, pruning) }
    }
    fn group_joinable(&mut self, idxs: &[usize]) -> Result<bool, SiftError> {
        let Some(rel) = self.rel else { return Ok(true) };
        if idxs.len() < 2 {
            return Ok(true);
        }
        let parts: Vec<_> = idxs.iter().map(|&i| &self.c_parts[i]).collect();
        unsafe { sift_r3_compact_group_joinable_try(rel, self.part_id, &parts) }
    }
    fn l0_due(&self, count: u32, bytes: u64, settled: u64, crowded: bool, threshold: u32) -> bool {
        sift_compact_l0_due(count as i32, bytes, settled, crowded, threshold as i32)
    }
    fn l1_due(&self, count: u32) -> bool {
        sift_compact_l1_due(count)
    }
    fn allow_overlap_reorder(&self) -> bool {
        self.allow_reorder
    }
    fn dead_rewrite_pct(&self) -> u64 {
        self.dead_pct
    }
    fn on_phase(&mut self, phase: PlanPhase) {
        let id = match phase {
            PlanPhase::PlanGroups => F2C_PV_CMP_PLAN_GROUPS,
            PlanPhase::EpochOrdered => F2C_PV_CMP_EPOCH_ORDERED,
            PlanPhase::EpochEnd => F2C_PV_CMP_EPOCH_END,
            PlanPhase::StraysOf => F2C_PV_CMP_STRAYS_OF,
            PlanPhase::MatchHosts => F2C_PV_CMP_MATCH_HOSTS,
            PlanPhase::PlanStrays => F2C_PV_CMP_PLAN_STRAYS,
            PlanPhase::AddGroupEx => F2C_PV_CMP_ADD_GROUP_EX,
            PlanPhase::PlanOverlap => F2C_PV_CMP_PLAN_OVERLAP,
            PlanPhase::AttachL2 => F2C_PV_CMP_ATTACH_L2,
        };
        (crate::host::bindings().preagg.f2c_phase_visit)(id);
    }
}
fn export_groups_to_pg<'a>(
    cx: McxtRef<'a>,
    groups: &[CompactGroup],
) -> Result<PgSlice<'a, CSiftCompactGroup>, SiftError> {
    let mut out = PgVec::with_capacity_in(cx, groups.len())?;
    for group in groups {
        out.push(CSiftCompactGroup {
            gens: cx.copy_slice(&group.gens)?.into_raw().cast(),
            output_bytes: group.output_bytes,
            n: group.gens.len() as i32,
            join: group.join,
            drain_l1: group.drain_l1,
            keep_level: group.keep_level,
            _pad: 0,
        })?;
    }
    out.into_slice()
}

pub(crate) unsafe fn sift_rs_compact_candidates<'a>(
    cx: McxtRef<'a>,
    parts: &[CSiftPartDesc],
) -> Result<PgSlice<'a, u64>, SiftError> {
    let parts: Vec<_> = parts.iter().map(to_manifest_desc).collect();
    let pct = unsafe { sift_dead_rewrite_pct }.max(0) as u64;
    cx.copy_slice(&compact_candidates(&parts, pct))
}

pub(crate) unsafe fn sift_rs_compact_plan_groups<'a>(
    cx: McxtRef<'a>,
    parts: &[CSiftPartDesc],
    before: Option<&[CSiftPartDesc]>,
    budget: u64,
    cut: Option<&CSiftCompactCut>,
    chain_ref: Option<&CSiftCompactChain>,
    ranges: Option<CompactRanges<'_>>,
) -> Result<PgSlice<'a, CSiftCompactGroup>, SiftError> {
    unsafe {
        let parts_s = parts;
        let mparts: Vec<ManifestPartDesc> = parts_s.iter().map(to_manifest_desc).collect();
        let mbefore: Option<Vec<ManifestPartDesc>> = before.map(|bs| bs.iter().map(to_manifest_desc).collect());
        let cut_val = cut.map(to_compact_cut);

        let (dead_pct, allow_reorder) = (sift_dead_rewrite_pct.max(0) as u64, xact::temp_file_limit() < 0);
        let chain_val = chain_ref
            .map(|ch| to_compact_chain(ch, opt_slice(ch.fold_gens, ch.nfold.max(0) as usize), dead_pct, allow_reorder));
        let mut hooks = PgPlanHooks {
            c_parts: parts_s,
            ranges,
            rel: chain_ref.and_then(|ch| ch.rel.as_ref()),
            part_id: chain_ref.map_or(0, |ch| ch.part_id),
            dead_pct,
            allow_reorder,
        };
        let groups = plan_compact_with_hooks(
            &mparts,
            mbefore.as_deref(),
            budget,
            cut_val.as_ref(),
            chain_val.as_ref(),
            &mut hooks,
        )?;
        export_groups_to_pg(cx, &groups)
    }
}
pub unsafe fn sift_compact_plan_all_cut<'a>(
    cx: McxtRef<'a>,
    parts_s: &[CSiftPartDesc],
    budget: u64,
    cut: &CSiftCompactCut,
) -> Result<PgSlice<'a, CSiftCompactGroup>, SiftError> {
    unsafe {
        (crate::host::bindings().preagg.f2c_phase_visit)(F2C_PV_CMP_PLAN_ALL_CUT);
        let mparts: Vec<ManifestPartDesc> = parts_s.iter().map(to_manifest_desc).collect();
        let cut_val = to_compact_cut(cut);
        let (dead_pct, allow_reorder) = (sift_dead_rewrite_pct.max(0) as u64, xact::temp_file_limit() < 0);
        let mut hooks = PgPlanHooks { c_parts: parts_s, ranges: None, rel: None, part_id: 0, dead_pct, allow_reorder };
        let groups = plan_compact_all_with_hooks(&mparts, budget, Some(&cut_val), &mut hooks)?;
        export_groups_to_pg(cx, &groups)
    }
}
