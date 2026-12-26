//! Thin C-ABI shim for `src/col/f2/compact/plan.c` and `strays.h`,
//! delegating all planning logic to `#![forbid(unsafe_code)]` `sift-f2-compact::plan`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PART_FLAG_HAS_TIME0;
use sift_abi::format::SIFT_PART_FLAG_HAS_TIME1;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::epoch::{CompactCut, EpochKind};
use sift_f2_compact::plan::{
    CompactChain, CompactGroup, CompactMode, CompactPolicy, compact_candidates,
    plan_compact_all_with_hooks, plan_compact_with_hooks,
};
use sift_f2_compact::strays::{PlanHooks, PlanPhase};
use sift_f2_manifest::SiftPartDesc as ManifestPartDesc;
use sift_host::SiftError;

use crate::f2_store::abi::SiftPartDesc;
use crate::f2_store::compact::core::{sift_compact_l0_due, sift_compact_l1_due};
use crate::f2c_preagg_derived_ffi::{
    F2C_PV_CMP_ADD_GROUP_EX, F2C_PV_CMP_ATTACH_L2, F2C_PV_CMP_EPOCH_END, F2C_PV_CMP_EPOCH_ORDERED,
    F2C_PV_CMP_MATCH_HOSTS, F2C_PV_CMP_PLAN_ALL_CUT, F2C_PV_CMP_PLAN_GROUPS,
    F2C_PV_CMP_PLAN_OVERLAP, F2C_PV_CMP_PLAN_STRAYS, F2C_PV_CMP_STRAYS_OF, f2c_phase_visit,
};
use crate::f2d_storage_ffi::compact_core_ffi::sift_rs_compact_ranges_overlap;
use crate::ffi_guard;
use crate::guard::opt_slice;

use crate::f2_store::common::pg_alloc_cur;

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
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCompactCut {
    pub slot: c_int,
    pub _pad0: u32,
    pub at: i64,
    pub tier: bool,
    pub _pad1: [u8; 3],
    pub epoch_kind: i32,
    pub epoch_mult: u32,
    pub _pad2: u32,
    pub time_unit: i64,
}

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
    pub rel: *mut c_void,
    pub part_id: u64,
}

const _: () = assert!(size_of::<CCompactChain>() == 64);

unsafe extern "C" {
    static sift_dead_rewrite_pct: c_int;
}
use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::sift_r3_temp_file_limit;

use crate::f2d_storage_ffi::compact_core_ffi::pg_leaves::sift_r3_compact_group_joinable_try;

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

fn to_compact_chain(ch: &CCompactChain, dead_pct: u64, allow_reorder: bool) -> CompactChain {
    // SAFETY: `ch.fold_gens` holds `ch.nfold` elements when non-null and positive.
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
    rel: *mut c_void,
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
        crate::guard::host_try(|eb| {
            // SAFETY: `ranges`, `c_parts[a]`, `c_parts[b]` are valid; catches PG errors via `SIFT_HOST_TRY`.
            unsafe {
                sift_rs_compact_ranges_overlap(
                    self.ranges,
                    (&self.c_parts[a] as *const SiftPartDesc).cast(),
                    (&self.c_parts[b] as *const SiftPartDesc).cast(),
                    pruning,
                    &mut ov,
                    eb,
                )
            }
        })?;
        Ok(ov)
    }

    fn group_joinable(&mut self, idxs: &[usize]) -> Result<bool, SiftError> {
        if self.rel.is_null() || idxs.len() < 2 {
            return Ok(true);
        }
        let ptrs: Vec<*const SiftPartDesc> =
            idxs.iter().map(|&i| &self.c_parts[i] as *const _).collect();
        let mut ok = false;
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_r3_compact_group_joinable_try` wraps PG calls in `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_compact_group_joinable_try(
                    self.rel,
                    self.part_id,
                    ptrs.as_ptr(),
                    ptrs.len() as c_int,
                    &mut ok,
                    eb,
                )
            }
        })?;
        Ok(ok)
    }

    fn l0_due(&self, count: u32, bytes: u64, settled: u64, crowded: bool, threshold: u32) -> bool {
        sift_compact_l0_due(count as c_int, bytes, settled, crowded, threshold as c_int)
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
    let alloc_n = groups.len().max(1);
    let raw = pg_alloc_cur(alloc_n * size_of::<CCompactGroup>(), false)?.cast::<CCompactGroup>();
    for (idx, g) in groups.iter().enumerate() {
        let gens_ptr = pg_alloc_cur(g.gens.len().max(1) * size_of::<u64>(), false)?.cast::<u64>();
        if !g.gens.is_empty() {
            // SAFETY: `gens_ptr` holds `g.gens.len()` writable `u64`s.
            unsafe { ptr::copy_nonoverlapping(g.gens.as_ptr(), gens_ptr, g.gens.len()) };
        }
        let cg = CCompactGroup {
            gens: gens_ptr,
            output_bytes: g.output_bytes,
            n: g.gens.len() as c_int,
            join: g.join,
            drain_l1: g.drain_l1,
            keep_level: g.keep_level,
            _pad: 0,
        };
        // SAFETY: `idx < alloc_n` inside `raw`.
        unsafe { raw.add(idx).write(cg) };
    }
    if !ngroups.is_null() {
        // SAFETY: `ngroups` is writable per caller contract.
        unsafe { ngroups.write(groups.len() as c_int) };
    }
    Ok(raw)
}

/// Returns part generations exceeding `sift_dead_rewrite_pct` (via `SIFT_RS_CALL`).
///
/// # Safety
/// `parts` must hold `nparts` valid descriptors; `n_out` and `out_ptr` must be valid.
pub(crate) unsafe fn sift_rs_compact_candidates(
    parts: *const SiftPartDesc,
    nparts: c_int,
    n_out: *mut c_int,
    out_ptr: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `parts` holds `nparts` valid `SiftPartDesc` values when non-null.
        let slice = unsafe { opt_slice(parts, nparts.max(0) as usize) };
        let mparts: Vec<ManifestPartDesc> = slice.iter().map(to_manifest_desc).collect();
        // SAFETY: reads PG GUC integer `sift_dead_rewrite_pct`.
        let pct = unsafe { sift_dead_rewrite_pct }.max(0) as u64;
        let cands = compact_candidates(&mparts, pct);
        let raw = pg_alloc_cur(cands.len().max(1) * size_of::<u64>(), false)?.cast::<u64>();
        if !cands.is_empty() {
            // SAFETY: `raw` holds `cands.len()` writable `u64`s.
            unsafe { ptr::copy_nonoverlapping(cands.as_ptr(), raw, cands.len()) };
        }
        // SAFETY: output pointers are valid per trampoline contract.
        unsafe {
            n_out.write(cands.len() as c_int);
            out_ptr.write(raw);
        }
        Ok(())
    })
}

/// Core `plan_groups` entrypoint for `plan_cut`, `plan_chained_cut`, and `plan_rewrites_cut`.
///
/// # Safety
/// Pointer arguments must satisfy C caller contracts; called via `SIFT_RS_CALL`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_compact_plan_groups(
    parts: *const SiftPartDesc,
    nparts: c_int,
    before: *const SiftPartDesc,
    nbefore: c_int,
    has_before: bool,
    budget: u64,
    cut: *const CCompactCut,
    chain: *const CCompactChain,
    ngroups: *mut c_int,
    out_ptr: *mut *mut CCompactGroup,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `parts` holds `nparts` valid entries when non-null.
        let parts_s = unsafe { opt_slice(parts, nparts.max(0) as usize) };
        let mparts: Vec<ManifestPartDesc> = parts_s.iter().map(to_manifest_desc).collect();
        let mbefore: Option<Vec<ManifestPartDesc>> = if has_before {
            // SAFETY: `before` holds `nbefore` valid entries when non-null.
            let bs = unsafe { opt_slice(before, nbefore.max(0) as usize) };
            Some(bs.iter().map(to_manifest_desc).collect())
        } else {
            None
        };
        // SAFETY: `cut` and `chain` are null or valid.
        let cut_val = unsafe { cut.as_ref() }.map(to_compact_cut);
        // SAFETY: `chain` is null or valid.
        let chain_ref = unsafe { chain.as_ref() };
        // SAFETY: reads PG GUC values `sift_dead_rewrite_pct` and `temp_file_limit`.
        let (dead_pct, allow_reorder) = unsafe {
            (
                sift_dead_rewrite_pct.max(0) as u64,
                sift_r3_temp_file_limit() < 0,
            )
        };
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
        // SAFETY: `out_ptr` is valid per trampoline contract.
        unsafe { out_ptr.write(raw) };
        Ok(())
    })
}

/// Entrypoint for `sift_compact_plan_all_cut` via `SIFT_RS_CALL`.
///
/// # Safety
/// `parts` must hold `nparts` valid descriptors; `cut`, `ngroups`, `out_ptr` valid.
pub(crate) unsafe fn sift_rs_compact_plan_all_cut(
    parts: *const SiftPartDesc,
    nparts: c_int,
    budget: u64,
    cut: *const CCompactCut,
    ngroups: *mut c_int,
    out_ptr: *mut *mut CCompactGroup,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    f2c_phase_visit(F2C_PV_CMP_PLAN_ALL_CUT);
    ffi_guard!(err, {
        // SAFETY: `parts` holds `nparts` valid entries when non-null.
        let parts_s = unsafe { opt_slice(parts, nparts.max(0) as usize) };
        let mparts: Vec<ManifestPartDesc> = parts_s.iter().map(to_manifest_desc).collect();
        // SAFETY: `cut` is null or valid.
        let cut_val = unsafe { cut.as_ref() }.map(to_compact_cut);
        // SAFETY: reads PG GUC values `sift_dead_rewrite_pct` and `temp_file_limit`.
        let (dead_pct, allow_reorder) = unsafe {
            (
                sift_dead_rewrite_pct.max(0) as u64,
                sift_r3_temp_file_limit() < 0,
            )
        };
        let mut hooks = PgPlanHooks {
            c_parts: parts_s,
            ranges: ptr::null_mut(),
            rel: ptr::null_mut(),
            part_id: 0,
            dead_pct,
            allow_reorder,
        };
        let groups = plan_compact_all_with_hooks(&mparts, budget, cut_val.as_ref(), &mut hooks)?;
        let raw = export_groups_to_pg(&groups, ngroups)?;
        // SAFETY: `out_ptr` is valid per trampoline contract.
        unsafe { out_ptr.write(raw) };
        Ok(())
    })
}
