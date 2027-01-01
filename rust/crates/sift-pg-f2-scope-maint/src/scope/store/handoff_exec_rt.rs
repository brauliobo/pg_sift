use super::pack_open::CSiftManifestScopeRef;
use super::pg_leaf::sift_host_current_mcxt;
#[cfg(feature = "testing")]
use super::pg_leaf::sift_pg_debug1;
use super::prebuilt_lineage::{CSiftLineageLog, sift_f2s_lineage_free};
use super::state::CSiftScopePartMapEntry;
use super::types::CScopeStorageFull;
use crate::cube::abi::Section;
use crate::cube::abi::SiftScopeAbsorbedC;
use crate::f2::consts::SIFT_SCOPE_POOL_INLINE;
use crate::f2::cube::abi::SiftScopePoolBudgetC;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePoolC, StringInfoDataC};
use crate::f2::cube::absorbed::sift_rs_f2a_scope_absorbed_read;
use crate::f2::cube::object::sift_rs_f2a_scope_meta_open_range;
use crate::f2::cube::out::ScopeOut;
use crate::f2::cube::pool::{sift_scpool_attach_budget, sift_scpool_close, sift_scpool_section};
use crate::f2::scope::common::SIFT_SMETA_NATIVE_V3;
use crate::scope::store::Phase;
use crate::scope::store::common::CScopeNewPart;
use crate::scope::store::cow::root::sift_f2s_obj_limit;
use crate::scope::store::handoff_rt::{build_handoff_object, rewrite_mpost};
use crate::scope::store::lineage::handoff::{
    CLineageHandoffOut, sift_rs_f2b_lineage_plan_map_exec, sift_rs_f2b_lineage_plan_v3_exec,
};
use crate::scope::store::lineage::remap::CSiftScopeGenSwap;
use crate::scope::store::lineage::rewrite::rewrite_ent_route;
use crate::scope::store::prebuilt_lineage::sift_rs_f2b_lineage_read;
use crate::scope::store::refresh::budget::{CSiftF2PartDiff, CSiftScopeRefreshBudget};
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
#[repr(C)]
#[derive(Debug)]
pub(crate) struct HandoffLayout {
    pub is_v3: bool,
    pub any_remapped: bool,
    pub _pad0: [u8; 2],
    pub new_nparts: u32,
    pub new_total_g: u64,
    pub new_max_gen: u64,
    pub nproduced_added: u32,
    pub nextra_added: u32,
    pub min_extra_added: u32,
    pub _pad1: u32,
    pub extra_added: *mut CScopeNewPart,
    pub extra_added_bytes: *mut u64,
    pub rem_retired: *mut u64,
    pub nrem_retired: u32,
    pub _pad2: u32,
    pub v3_part_dir: StringInfoDataC,
    pub new_parts: *mut CSiftScopePartMapEntry,
    pub owners: *mut u64,
    pub remap: *mut u32,
    pub gen_swaps: *mut CSiftScopeGenSwap,
    pub ngen_swaps: u32,
    pub _pad3: u32,
}
#[repr(C)]
#[derive(Debug)]
pub struct CScopeHandoffPlan {
    pub(crate) layout: HandoffLayout,
    pub mpost_pool: SiftScopePoolC,
    pub has_mpost_pool: bool,
    pub _pad4: [u8; 7],
    pub ent_route_pool: SiftScopePoolC,
    pub has_ent_route_pool: bool,
    pub _pad5: [u8; 7],
    pub remap_pool: SiftScopePoolC,
    pub has_remap_pool: bool,
    pub has_remapped_meta: bool,
    pub _pad6: [u8; 6],
    pub pool_budget: *mut SiftScopePoolBudgetC,
}
sift_pg_base::from_zeros!(HandoffLayout, CScopeHandoffPlan);
use crate::f2::scope::store::types::CScopeObjectOutput;
const _: () = {
    assert!(size_of::<CScopeHandoffPlan>() == 4584);
    assert!(offset_of!(HandoffLayout, new_nparts) == 4);
    assert!(offset_of!(HandoffLayout, extra_added) == 40);
    assert!(offset_of!(HandoffLayout, v3_part_dir) == 72);
    assert!(offset_of!(HandoffLayout, new_parts) == 96);
    assert!(offset_of!(HandoffLayout, gen_swaps) == 120);
    assert!(offset_of!(CScopeHandoffPlan, mpost_pool) == 136);
    assert!(offset_of!(CScopeHandoffPlan, has_mpost_pool) == 1608);
    assert!(offset_of!(CScopeHandoffPlan, ent_route_pool) == 1616);
    assert!(offset_of!(CScopeHandoffPlan, remap_pool) == 3096);
    assert!(offset_of!(CScopeHandoffPlan, pool_budget) == 4576);
    assert!(size_of::<CScopeObjectOutput>() == 1480);
};
use crate::scope::store::rt::sift_pg_w4_maint_step_bytes;
#[inline]
fn sift_pg_w4_maint_mem_budget() -> u64 {
    crate::host::sift_mem_budget_bytes(sift_pg_base::pg::BudgetKind::MAINT_MEM.as_raw(), 1, 1) as u64
}
#[cfg(feature = "testing")]
use crate::pg::externs::sift_f2_scope_note;
fn handoff_plan_fill(plan: &mut HandoffLayout, out: &CLineageHandoffOut) {
    plan.new_nparts = out.new_nparts;
    plan.new_total_g = out.new_total_g;
    plan.new_max_gen = out.new_max_gen;
    plan.any_remapped = out.any_remapped;
    plan.extra_added = out.extra_added;
    plan.extra_added_bytes = out.extra_added_bytes;
    plan.nextra_added = out.nextra_added;
    plan.min_extra_added = out.min_extra_added;
    plan.nproduced_added = out.nproduced_added;
    plan.gen_swaps = out.gen_swaps;
    plan.ngen_swaps = out.ngen_swaps;
    plan.rem_retired = out.rem_retired;
    plan.nrem_retired = out.nrem_retired;
    plan.new_parts = out.new_parts;
    plan.owners = out.owners;
    plan.remap = out.remap;
    if !out.v3_part_dir_data.is_null() {
        plan.v3_part_dir.data = out.v3_part_dir_data.cast();
        plan.v3_part_dir.len = out.v3_part_dir_len as i32;
        plan.v3_part_dir.maxlen = (out.v3_part_dir_len as i32) + 1;
    }
}
unsafe fn handoff_pool_open(
    pool: &mut SiftScopePoolC,
    has_pool: &mut bool,
    limit: u64,
    pb: *mut SiftScopePoolBudgetC,
) -> Result<(), SiftError> {
    unsafe {
        let mcxt = sift_host_current_mcxt();
        crate::cube::pool::sift_rs_f2a_scpool_init_blk(
            pool,
            sift_pg_base::pg::context(mcxt),
            limit,
            crate::f2::cube::abi::SIFT_SCOPE_POOL_BLK,
            crate::f2::cube::abi::SIFT_SCOPE_SPILL_SLOTS,
        )?;
        if !pb.is_null() {
            sift_scpool_attach_budget(&mut *pool, pb.cast());
        }
        *has_pool = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2s_lineage_plan_free(p: &mut CScopeHandoffPlan) {
    unsafe {
        if p.has_mpost_pool {
            sift_scpool_close(&raw mut p.mpost_pool);
        }
        if p.has_ent_route_pool {
            sift_scpool_close(&raw mut p.ent_route_pool);
        }
        if p.has_remap_pool {
            sift_scpool_close(&raw mut p.remap_pool);
        }
        let ptrs: [*mut c_void; 8] = [
            p.layout.gen_swaps.cast(),
            p.layout.extra_added.cast(),
            p.layout.extra_added_bytes.cast(),
            p.layout.rem_retired.cast(),
            p.layout.v3_part_dir.data.cast(),
            p.layout.owners.cast(),
            p.layout.new_parts.cast(),
            p.layout.remap.cast(),
        ];
        for ptr in ptrs {
            sift_pg_base::guard::free_opt(ptr);
        }
        *p = FromZeros::new_zeroed();
    }
}
pub(crate) unsafe fn sift_f2s_lineage_plan_handoff(
    rel: &HostRel,
    old: &SiftScopeMetaC,
    diff: &CSiftF2PartDiff,
    read_bloom: u64,
    allow_extra_added: bool,
    state: &mut CScopeHandoffPlan,
) -> Result<bool, SiftError> {
    unsafe {
        let saved_pb = state.pool_budget;
        *state = FromZeros::new_zeroed();
        state.pool_budget = saved_pb;
        let plan = &mut state.layout;
        let mut log = CSiftLineageLog::default();
        if diff.nretired == 0 {
            return Ok(false);
        }
        let mut found = false;
        sift_rs_f2b_lineage_read(rel.as_ptr(), &mut log, &mut found)?;
        if !found {
            return Ok(false);
        }
        plan.is_v3 = (old.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0 && old.part_dir.len() > 0;
        Phase::CompactPlanHandoffMap.visit();
        let mut absorbed = SiftScopeAbsorbedC::default();
        let mut out = CLineageHandoffOut::default();
        (if plan.is_v3 { Phase::PlanHandoffV3 } else { Phase::PlanHandoffMap }).visit();
        sift_rs_f2a_scope_absorbed_read(old.absorbed.get(), &mut absorbed)?;
        Phase::HandoffProduced.visit();
        let ok = if plan.is_v3 {
            sift_rs_f2b_lineage_plan_v3_exec(
                old,
                &*(&raw const old.root_v3).cast(),
                old.hdr.nparts,
                old.hdr.total_granules,
                old.hdr.max_part_gen,
                diff,
                &log,
                &absorbed,
                read_bloom,
                allow_extra_added,
                &mut out,
            )?;
            if out.ok {
                Phase::CoalesceRuns.visit();
                handoff_plan_fill(plan, &out);
            }
            #[cfg(feature = "testing")]
            sift_pg_debug1(c"scope handoff v3 complete".as_ptr());
            out.ok
        } else {
            sift_rs_f2b_lineage_plan_map_exec(
                old.partmap.get(),
                old.part_owner.get(),
                old.hdr.nparts,
                old.hdr.total_granules,
                old.hdr.max_part_gen,
                diff,
                &log,
                &absorbed,
                read_bloom,
                allow_extra_added,
                &mut out,
            )?;
            if out.ok {
                handoff_plan_fill(plan, &out);
            }
            out.ok
        };
        sift_f2s_lineage_free(&mut log);
        Ok(ok)
    }
}
unsafe fn apply_meta(
    old: &SiftScopeMetaC,
    state: &mut CScopeHandoffPlan,
    out: &mut SiftScopeMetaC,
) -> Result<bool, SiftError> {
    unsafe {
        let plan = &state.layout;
        if !plan.is_v3 && plan.any_remapped {
            handoff_pool_open(
                &mut state.remap_pool,
                &mut state.has_remap_pool,
                sift_f2s_obj_limit(),
                state.pool_budget,
            )?;
            build_handoff_object(old, plan, None, &mut state.remap_pool)?;
            let remapped_sec = sift_scpool_section(&state.remap_pool);
            state.has_remapped_meta = sift_rs_f2a_scope_meta_open_range(out, remapped_sec, 0)?;
            return Ok(state.has_remapped_meta);
        }
        sift_pg_base::guard::copy_opt(old, out, 1);
        out.hdr.nparts = plan.new_nparts;
        out.hdr.total_granules = plan.new_total_g;
        out.hdr.max_part_gen = plan.new_max_gen;
        if plan.is_v3 {
            let part_dir = &plan.v3_part_dir;
            out.part_dir.set(sift_pg_base::guard::opt_slice(part_dir.data.cast::<u8>(), part_dir.len as usize).into());
            sift_pg_base::guard::copy_opt(
                plan.v3_part_dir.data.cast::<u8>(),
                (&raw mut out.root_v3).cast::<u8>(),
                size_of::<crate::f2::cube::abi::ScopeRootV3C>(),
            );
        } else {
            let nparts = plan.new_nparts as usize;
            let partmap = sift_pg_base::guard::opt_slice(
                plan.new_parts.cast::<u8>(),
                nparts * size_of::<CSiftScopePartMapEntry>(),
            );
            out.partmap.set(partmap.into());
            if !plan.owners.is_null() {
                let owners = sift_pg_base::guard::opt_slice(plan.owners.cast::<u8>(), nparts * 8);
                out.part_owner.set(owners.into());
            }
        }
        if !old.member_postings.is_empty() {
            out.member_postings.set(rewrite_handoff_section(
                &mut *&raw mut state.mpost_pool,
                &mut state.has_mpost_pool,
                &mut *state.pool_budget,
                |sw| rewrite_mpost(sw, old, plan),
            )?);
        }
        if !old.ent_route.is_empty() {
            out.ent_route.set(rewrite_handoff_section(
                &mut *&raw mut state.ent_route_pool,
                &mut state.has_ent_route_pool,
                &mut *state.pool_budget,
                |sw| rewrite_ent_route(sw, old.ent_route.get(), plan),
            )?);
        }
        Ok(true)
    }
}
unsafe fn rewrite_handoff_section(
    pool: *mut SiftScopePoolC,
    has_pool: &mut bool,
    pb: *mut SiftScopePoolBudgetC,
    f: impl FnOnce(&mut dyn ScopeOut) -> Result<(), SiftError>,
) -> Result<Section<'static>, SiftError> {
    unsafe {
        handoff_pool_open(&mut *pool, has_pool, SIFT_SCOPE_POOL_INLINE, pb)?;
        f(&mut *pool)?;
        Ok(sift_scpool_section(pool))
    }
}
pub(crate) unsafe fn sift_f2s_lineage_compose_handoff(
    rel: &HostRel,
    old: &SiftScopeMetaC,
    diff: &mut CSiftF2PartDiff,
    read_bloom: u64,
    state: &mut CScopeHandoffPlan,
    handed_off: &mut SiftScopeMetaC,
) -> Result<bool, SiftError> {
    unsafe {
        if !sift_f2s_lineage_plan_handoff(rel, old, diff, read_bloom, true, state)? {
            return Ok(false);
        }
        if !apply_meta(old, state, handed_off)? {
            sift_f2s_lineage_plan_free(state);
            return Ok(false);
        }
        let plan = &state.layout;
        diff.retired = plan.rem_retired;
        diff.nretired = plan.nrem_retired;
        diff.added = plan.extra_added;
        diff.added_bytes = plan.extra_added_bytes;
        diff.nadded = plan.nextra_added;
        diff.min_added = plan.min_extra_added;
        diff.nbridged = 0;
        diff.bridged_rows = 0;
        diff.kept_rows = diff.kept_rows.max(1);
        #[cfg(feature = "testing")]
        {
            super::stats_test::sift_f2_scope_note_metadata_swap();
            super::stats_test::sift_f2_scope_note_lineage_replay(u64::from(plan.nproduced_added));
        }
        Ok(true)
    }
}
pub(crate) unsafe fn sift_f2s_lineage_try_handoff(
    storage: &CScopeStorageFull,
    rel: &HostRel,
    old: &SiftScopeMetaC,
    diff: &CSiftF2PartDiff,
    read_bloom: u64,
    sref: &mut CSiftManifestScopeRef,
    summary: Option<&mut sift_pg_base::abi::sift_types::CSiftPartDesc>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut plan: CScopeHandoffPlan = FromZeros::new_zeroed();
        let started = sift_pg_w4_maint_step_bytes();
        if !sift_f2s_lineage_plan_handoff(rel, old, diff, read_bloom, false, &mut plan)? {
            return Ok(false);
        }
        if !storage.reserve_publication(started) {
            *sref = CSiftManifestScopeRef::default();
            sift_f2s_lineage_plan_free(&mut plan);
            return Ok(true);
        }
        let mut out: CScopeObjectOutput = FromZeros::new_zeroed();
        {
            let mut budget = CSiftScopeRefreshBudget::new(sift_host_current_mcxt(), sift_pg_w4_maint_mem_budget());
            budget.attach(&mut out);
            out.pool.borrow_source = old.chunk_reader;
            let (new_hdr, need_rewrite) = build_handoff_object(old, &plan.layout, summary.as_deref(), &mut out.pool)?;
            if storage.publish_borrowed(
                old.hdr.scope_ord as i32,
                old,
                &mut out,
                new_hdr.flags,
                !need_rewrite,
                sref,
                summary,
                started,
            )? {
                #[cfg(feature = "testing")]
                {
                    super::stats_test::sift_f2_scope_note_metadata_swap();
                    super::stats_test::sift_f2_scope_note_lineage_replay(u64::from(plan.layout.nproduced_added));
                    sift_f2_scope_note(c"handoff".as_ptr(), false);
                }
            }
            sift_f2s_lineage_plan_free(&mut plan);
        }
        Ok(true)
    }
}
