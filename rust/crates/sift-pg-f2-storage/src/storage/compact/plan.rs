use crate::f2::consts::{
    F2C_PV_CMP_ADD_GROUP_EX, F2C_PV_CMP_ATTACH_L2, F2C_PV_CMP_EPOCH_END, F2C_PV_CMP_EPOCH_ORDERED,
    F2C_PV_CMP_MATCH_HOSTS, F2C_PV_CMP_PLAN_ALL_CUT, F2C_PV_CMP_PLAN_GROUPS,
    F2C_PV_CMP_PLAN_OVERLAP, F2C_PV_CMP_PLAN_STRAYS, F2C_PV_CMP_STRAYS_OF,
};
use crate::f2::storage::abi::SiftPartDesc;
use crate::f2::storage::common::pg_alloc_cur;
use crate::f2::storage::compact::core::{sift_compact_l0_due, sift_compact_l1_due};
use crate::f2::storage::compact::runner::sift_rs_compact_ranges_overlap;
use crate::guard::opt_slice;
use crate::host::f2c_phase_visit;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::{SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_compact::epoch::{CompactCut, EpochKind};
use sift_f2_compact::plan::{
    CompactChain, CompactGroup, CompactMode, CompactPolicy, compact_candidates,
    plan_compact_all_with_hooks, plan_compact_with_hooks,
};
use sift_f2_compact::strays::{PlanHooks, PlanPhase};
use sift_f2_manifest::SiftPartDesc as ManifestPartDesc;
use sift_host::SiftError;
/// C-ABI mirror of `SiftCompactGroup` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCompactGroup {
    pub gens: *mut u64,
    pub output_bytes: u64,
    pub n: c_int,
    pub join: bool,
    pub drain_l1: bool,
    pub keep_level: bool,
    pub _pad: u8,
}
const _: () = assert!(size_of::<CCompactGroup>() == 24);
/// C-ABI mirror of `SiftCompactCut` (40 bytes).
pub use crate::f2::storage::part::prune::CCompactCut;
const _: () = assert!(size_of::<CCompactCut>() == 40);
/// C-ABI mirror of `SiftCompactPolicy` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCompactPolicy {
    pub l0_threshold: c_int,
    pub _pad: u32,
    pub dead_scale: f64,
}
const _: () = assert!(size_of::<CCompactPolicy>() == 16);
/// C-ABI mirror of `SiftCompactChain` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCompactChain {
    pub policy: CCompactPolicy,
    pub fold_gens: *const u64,
    pub nfold: c_int,
    pub dirty_time: u16,
    pub l0_crowded: bool,
    pub defer_l2_tiered: bool,
    pub rewrite_dead: bool,
    pub keep_dead: bool,
    pub _pad0: [u8; 2],
    pub mode: i32,
    pub ranges: *mut c_void,
    pub rel: *mut HostRel,
    pub part_id: u64,
}
const _: () = assert!(size_of::<CCompactChain>() == 64);
use crate::f2::storage::compact::runner::f2cv_op::sift_r3_temp_file_limit;
use crate::f2::storage::compact::runner::pg_leaves::sift_r3_compact_group_joinable_try;
use sift_pg_base::pg::externs::sift_dead_rewrite_pct;
#[inline]
pub(crate) fn sift_part_has_time(d: &SiftPartDesc, slot: usize) -> bool {
    let flag = if slot == 0 {
        SIFT_PART_FLAG_HAS_TIME0
    } else {
        SIFT_PART_FLAG_HAS_TIME1
    };
    (u32::from(d.flags) & flag) != 0 && d.time_min[slot] <= d.time_max[slot]
}
fn to_manifest_desc(d: &SiftPartDesc) -> ManifestPartDesc {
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
fn to_compact_cut(c: &CCompactCut) -> CompactCut {
    let epoch_kind = match c.epoch_kind {
        1 => EpochKind::Day,
        2 => EpochKind::Week,
        3 => EpochKind::Month,
        4 => EpochKind::Quarter,
        5 => EpochKind::Year,
        _ => EpochKind::None,
    };
    CompactCut {
        slot: c.slot.max(0) as usize,
        at: c.at,
        tier: c.tier,
        epoch_kind,
        epoch_mult: c.epoch_mult as u32,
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
fn to_compact_chain(ch: &CCompactChain, dead_pct: u64, allow_reorder: bool) -> CompactChain {
    let fold_gens = unsafe { opt_slice(ch.fold_gens, ch.nfold.max(0) as usize) }.to_vec();
    CompactChain {
        policy: CompactPolicy {
            l0_threshold: ch.policy.l0_threshold,
            dead_scale: ch.policy.dead_scale,
            dead_rewrite_pct: dead_pct,
        },
        fold_gens,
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
    c_parts: &'a [SiftPartDesc],
    ranges: *mut c_void,
    rel: *mut HostRel,
    part_id: u64,
    dead_pct: u64,
    allow_reorder: bool,
}
impl PlanHooks for PgPlanHooks<'_> {
    fn has_ranges(&self) -> bool {
        !self.ranges.is_null()
    }
    fn ranges_overlap(&mut self, a: usize, b: usize, pruning: bool) -> Result<bool, SiftError> {
        let mut ov = false;
        unsafe {
            sift_rs_compact_ranges_overlap(
                self.ranges,
                (&raw const self.c_parts[a]).cast(),
                (&raw const self.c_parts[b]).cast(),
                pruning,
                &mut ov,
            )
        }?;
        Ok(ov)
    }
    fn group_joinable(&mut self, idxs: &[usize]) -> Result<bool, SiftError> {
        if self.rel.is_null() || idxs.len() < 2 {
            return Ok(true);
        }
        let ptrs: Vec<*const SiftPartDesc> =
            idxs.iter().map(|&i| &self.c_parts[i] as *const _).collect();
        sift_pg_base::guard::host_out(false, |output, eb| unsafe {
            sift_r3_compact_group_joinable_try(
                self.rel,
                self.part_id,
                ptrs.as_ptr(),
                ptrs.len() as i32,
                output,
                eb,
            )
        })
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
        f2c_phase_visit(id);
    }
}
fn export_groups_to_pg(
    groups: &[CompactGroup],
    ngroups: *mut c_int,
) -> Result<*mut CCompactGroup, SiftError> {
    unsafe {
        let alloc_n = groups.len().max(1);
        let raw =
            pg_alloc_cur(alloc_n * size_of::<CCompactGroup>(), false)?.cast::<CCompactGroup>();
        for (idx, g) in groups.iter().enumerate() {
            let gens_ptr =
                pg_alloc_cur(g.gens.len().max(1) * size_of::<u64>(), false)?.cast::<u64>();
            if !g.gens.is_empty() {
                ptr::copy_nonoverlapping(g.gens.as_ptr(), gens_ptr, g.gens.len());
            }
            let cg = CCompactGroup {
                gens: gens_ptr,
                output_bytes: g.output_bytes,
                n: g.gens.len() as i32,
                join: g.join,
                drain_l1: g.drain_l1,
                keep_level: g.keep_level,
                _pad: 0,
            };
            raw.add(idx).write(cg);
        }
        if !ngroups.is_null() {
            ngroups.write(groups.len() as i32);
        }
        Ok(raw)
    }
}
pub(crate) unsafe fn sift_rs_compact_candidates(
    parts: &[SiftPartDesc],

    n_out: *mut c_int,
    out_ptr: *mut *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let slice = parts;
        let mparts: Vec<ManifestPartDesc> = slice.iter().map(to_manifest_desc).collect();
        let pct = sift_dead_rewrite_pct.max(0) as u64;
        let cands = compact_candidates(&mparts, pct);
        let raw = pg_alloc_cur(cands.len().max(1) * size_of::<u64>(), false)?.cast::<u64>();
        sift_pg_base::guard::write_slice(raw, cands.as_ref());
        n_out.write(cands.len() as i32);
        out_ptr.write(raw);
        Ok(())
    }
}
pub(crate) struct SiftRsCompactPlanGroupsArgs<'a0> {
    pub(crate) parts: &'a0 [SiftPartDesc],
    pub(crate) before: *const SiftPartDesc,
    pub(crate) nbefore: c_int,
    pub(crate) has_before: bool,
    pub(crate) budget: u64,
    pub(crate) cut: *const CCompactCut,
    pub(crate) chain: *const CCompactChain,
    pub(crate) ngroups: *mut c_int,
    pub(crate) out_ptr: *mut *mut CCompactGroup,
}
pub(crate) unsafe fn sift_rs_compact_plan_groups(
    SiftRsCompactPlanGroupsArgs {
        parts,
        before,
        nbefore,
        has_before,
        budget,
        cut,
        chain,
        ngroups,
        out_ptr,
    }: SiftRsCompactPlanGroupsArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let parts_s = parts;
        let mparts: Vec<ManifestPartDesc> = parts_s.iter().map(to_manifest_desc).collect();
        let mbefore: Option<Vec<ManifestPartDesc>> = if has_before {
            let bs = opt_slice(before, nbefore.max(0) as usize);
            Some(bs.iter().map(to_manifest_desc).collect())
        } else {
            None
        };
        let cut_val = cut.as_ref().map(to_compact_cut);
        let chain_ref = chain.as_ref();
        let (dead_pct, allow_reorder) = (
            sift_dead_rewrite_pct.max(0) as u64,
            sift_r3_temp_file_limit() < 0,
        );
        let chain_val = chain_ref.map(|ch| to_compact_chain(ch, dead_pct, allow_reorder));
        let mut hooks = PgPlanHooks {
            c_parts: parts_s,
            ranges: chain_ref.map_or(ptr::null_mut(), |ch| ch.ranges),
            rel: chain_ref.map_or(ptr::null_mut(), |ch| ch.rel),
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
        let raw = export_groups_to_pg(&groups, ngroups)?;
        out_ptr.write(raw);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_compact_plan_all_cut(
    parts: *const SiftPartDesc,
    nparts: c_int,
    budget: u64,
    cut: *const CCompactCut,
    ngroups: *mut c_int,
    out_ptr: *mut *mut CCompactGroup,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f2c_phase_visit(F2C_PV_CMP_PLAN_ALL_CUT);
        {
            let _f = || {
                let parts_s = opt_slice(parts, nparts.max(0) as usize);
                let mparts: Vec<ManifestPartDesc> = parts_s.iter().map(to_manifest_desc).collect();
                let cut_val = cut.as_ref().map(to_compact_cut);
                let (dead_pct, allow_reorder) = (
                    sift_dead_rewrite_pct.max(0) as u64,
                    sift_r3_temp_file_limit() < 0,
                );
                let mut hooks = PgPlanHooks {
                    c_parts: parts_s,
                    ranges: ptr::null_mut(),
                    rel: ptr::null_mut(),
                    part_id: 0,
                    dead_pct,
                    allow_reorder,
                };
                let groups =
                    plan_compact_all_with_hooks(&mparts, budget, cut_val.as_ref(), &mut hooks)?;
                let raw = export_groups_to_pg(&groups, ngroups)?;
                out_ptr.write(raw);
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        }
    }
}
