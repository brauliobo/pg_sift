use super::ops_api::sift_f2s_refresh_budget_attach;
use super::pack_open::CSiftManifestScopeRef;
use super::pg_leaf::sift_host_current_mcxt;
#[cfg(feature = "testing")]
use super::pg_leaf::sift_pg_debug1;
use super::prebuilt_lineage::{CSiftLineageEvent, CSiftLineageLog, sift_f2s_lineage_free};
use super::scan_storage::CSiftScopeStorage;
use super::spill_handoff::CSiftScopePoolBudget;
use super::state::{CScopePartitionV3, CSiftScopePartMapEntry};
use super::storage_api::{
    SiftF2sPublishBorrowedObjectArgs, sift_f2s_publish_borrowed_object,
    sift_f2s_reserve_publication,
};
use crate::f2::consts::SIFT_SCOPE_POOL_INLINE;
use crate::f2::cube::abi::{
    SiftScopeMetaC, SiftScopeMetaHeaderC, SiftScopePoolC, SiftScopeSectionC, StringInfoDataC,
};
use crate::f2::cube::absorbed::sift_rs_f2a_scope_absorbed_read;
use crate::f2::cube::native_v3::{sift_rs_f2a_v3_part_dir_find_at, sift_v3_part_dir_crc};
use crate::f2::cube::pool::{
    sift_rs_f2a_scpool_init, sift_scpool_attach_budget, sift_scpool_close, sift_scpool_section,
};
use crate::f2::cube::route_api::object::sift_scope_meta_open_range;
use crate::f2::scope::common::SIFT_SMETA_NATIVE_V3;
use crate::scope::store::Phase;
use crate::scope::store::cow::root::sift_f2s_obj_limit;
use crate::scope::store::lineage::api::{
    sift_f2s_handoff_build_object, sift_f2s_handoff_rewrite_ent_route,
    sift_f2s_handoff_rewrite_mpost, sift_f2s_lineage_read,
};
use crate::scope::store::lineage::handoff::{
    CLineageHandoffOut, CSiftHandoffAffPart, SiftRsF2bLineagePlanMapExecArgs,
    SiftRsF2bLineagePlanV3ExecArgs, sift_rs_f2b_lineage_plan_map_exec,
    sift_rs_f2b_lineage_plan_v3_exec,
};
use crate::scope::store::lineage::remap::{
    CScopeGenerationRunV3, CSiftHandoffRemap, CSiftLineageGranMap, CSiftScopeGenSwap,
    sift_f2s_lineage_map_holds,
};
use crate::scope::store::pg::{SiftPgW4V3RemapRunArgs, sift_pg_w4_v3_remap_run};
use crate::scope::store::refresh::budget::{
    CSiftF2PartDiff, CSiftScopeNewPart, CSiftScopeRefreshBudget, sift_f2s_refresh_budget_prepare,
};
use crate::scope::store::types::CScopeWrite;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
/// Exact C ABI mirror of `SiftScopeHandoffPlan` (4584 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CScopeHandoffPlan {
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
    pub extra_added: *mut CSiftScopeNewPart,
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
    pub pool_budget: *mut CSiftScopePoolBudget,
}
sift_pg_base::from_zeros!(CScopeHandoffPlan);
use crate::f2::scope::store::types::CScopeObjectOutput;
const _: () = {
    assert!(size_of::<CScopeHandoffPlan>() == 4584);
    assert!(offset_of!(CScopeHandoffPlan, new_nparts) == 4);
    assert!(offset_of!(CScopeHandoffPlan, extra_added) == 40);
    assert!(offset_of!(CScopeHandoffPlan, v3_part_dir) == 72);
    assert!(offset_of!(CScopeHandoffPlan, new_parts) == 96);
    assert!(offset_of!(CScopeHandoffPlan, gen_swaps) == 120);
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
    crate::host::sift_mem_budget_bytes(2, 1, 1) as u64
}
#[cfg(feature = "testing")]
use crate::pg::externs::sift_f2_scope_note;
#[inline]
unsafe extern "C" fn sift_scpool_write_cb(arg: *mut c_void, bytes: *const c_void, len: u64) {
    unsafe { crate::f2::cube::api_io::sift_scpool_write_cb(arg.cast(), bytes.cast(), len) }
}
#[inline]
unsafe extern "C" fn sift_scpool_borrow(
    arg: *mut c_void,
    src: *mut c_void,
    off: u64,
    len: u64,
) -> bool {
    unsafe {
        crate::f2::cube::api_build::sift_scpool_borrow(arg, src.cast_const().cast(), off, len)
    }
}
unsafe fn lh_map_holds_cb(
    ev: *const CSiftLineageEvent,
    gm: *const CSiftLineageGranMap,
    absorbed: *const c_void,
    read_bloom: u64,
    ok_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        Phase::MapsHold.visit();
        *ok_out = sift_f2s_lineage_map_holds(ev.cast(), &*gm, absorbed, read_bloom);
    }
    SiftStatus::Ok
}
unsafe fn lh_v3_find_part_cb(
    old_v: *const crate::cube::abi::SiftScopeMetaC,
    part_id: u64,
    found_out: *mut bool,
    pidx_out: *mut u64,
    pdir_out: *mut CScopePartitionV3,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_rs_f2a_v3_part_dir_find_at(
            old_v,
            part_id,
            pidx_out,
            pdir_out.cast(),
            found_out,
            &mut *err,
        )
    }
}
#[derive(Debug)]
pub struct LhV3RemapCbArgs {
    pub old_v: *const crate::cube::abi::SiftScopeMetaC,
    pub diff: *const CSiftF2PartDiff,
    pub log: *const CSiftLineageLog,
    pub aff: *mut CSiftHandoffAffPart,
    pub naff: u32,
    pub naff_runs: u32,
    pub runs: *mut CScopeGenerationRunV3,
    pub read_bloom: u64,
    pub ok_out: *mut bool,
    pub out: *mut CSiftHandoffRemap,
    pub err: *mut SiftErrBuf,
}
unsafe fn lh_v3_remap_cb(
    LhV3RemapCbArgs {
        old_v,
        diff,
        log,
        aff,
        naff,
        naff_runs,
        runs,
        read_bloom,
        ok_out,
        out,
        err,
    }: LhV3RemapCbArgs,
) -> SiftStatus {
    unsafe {
        sift_pg_w4_v3_remap_run(SiftPgW4V3RemapRunArgs {
            old: old_v,
            diff,
            log,
            aff,
            naff,
            naff_runs,
            runs,
            read_bloom,
            ok_out,
            out,
            err: &mut *err,
        })
    }
}
unsafe fn lh_v3_crc_cb(buf: *const u8, len: u64) -> u32 {
    unsafe { sift_v3_part_dir_crc(buf.cast(), len) }
}
fn handoff_plan_fill(plan: &mut CScopeHandoffPlan, out: &CLineageHandoffOut) {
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
    pool: *mut SiftScopePoolC,
    has_pool: &mut bool,
    limit: u64,
    pb: *mut CSiftScopePoolBudget,
) -> CScopeWrite {
    unsafe {
        let mcxt = sift_host_current_mcxt();
        pg_global::call(|eb| sift_rs_f2a_scpool_init(pool, mcxt, limit, eb));
        if !pb.is_null() {
            sift_scpool_attach_budget(pool, pb.cast());
        }
        *has_pool = true;
        let mut sw: CScopeWrite = FromZeros::new_zeroed();
        sw.append = Some(sift_scpool_write_cb);
        sw.arg = pool.cast();
        sw
    }
}
pub(crate) unsafe fn sift_f2s_lineage_plan_free(plan: *mut CScopeHandoffPlan) {
    unsafe {
        if plan.is_null() {
            return;
        }
        let p = &mut *plan;
        {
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
                p.gen_swaps.cast(),
                p.extra_added.cast(),
                p.extra_added_bytes.cast(),
                p.rem_retired.cast(),
                p.v3_part_dir.data.cast(),
                p.owners.cast(),
                p.new_parts.cast(),
                p.remap.cast(),
            ];
            for ptr in ptrs {
                sift_pg_base::guard::free_opt(ptr);
            }
            ptr::write_bytes(plan, 0, 1);
        }
    }
}
pub(crate) unsafe fn sift_f2s_lineage_plan_handoff(
    rel: *mut HostRel,
    old_ptr: *const SiftScopeMetaC,
    diff: *const CSiftF2PartDiff,
    read_bloom: u64,
    allow_extra_added: bool,
    plan_ptr: *mut CScopeHandoffPlan,
) -> bool {
    unsafe {
        let plan = &mut *plan_ptr;
        let saved_pb = plan.pool_budget;
        ptr::write_bytes(plan_ptr, 0, 1);
        plan.pool_budget = saved_pb;
        let mut log = CSiftLineageLog::default();
        if (*diff).nretired == 0 || !sift_f2s_lineage_read(rel, &mut log) {
            return false;
        }
        let old = &*old_ptr;
        plan.is_v3 = (old.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0 && old.part_dir.len > 0;
        Phase::CompactPlanHandoffMap.visit();
        let mut absorbed = [0u64; 8];
        let mut out = CLineageHandoffOut::default();
        (if plan.is_v3 {
            Phase::PlanHandoffV3
        } else {
            Phase::PlanHandoffMap
        })
        .visit();
        pg_global::call(|eb| {
            sift_rs_f2a_scope_absorbed_read(
                (&raw const old.absorbed),
                absorbed.as_mut_ptr().cast(),
                eb,
            )
        });
        Phase::HandoffProduced.visit();
        let ok = if plan.is_v3 {
            pg_global::result(|| {
                sift_rs_f2b_lineage_plan_v3_exec(
                    old_ptr,
                    (&raw const old.part_dir).cast(),
                    (&raw const old.root_v3).cast(),
                    old.hdr.nparts,
                    old.hdr.total_granules,
                    old.hdr.max_part_gen,
                    SiftRsF2bLineagePlanV3ExecArgs {
                        diff,
                        log: &log,
                        absorbed: absorbed.as_ptr().cast(),
                        read_bloom,
                        allow_extra: allow_extra_added,
                        map_holds_cb: lh_map_holds_cb,
                        find_part_cb: lh_v3_find_part_cb,
                        remap_cb: lh_v3_remap_cb,
                        crc_cb: lh_v3_crc_cb,
                        out: &mut out,
                    },
                )
            });
            if out.ok {
                Phase::CoalesceRuns.visit();
                handoff_plan_fill(plan, &out);
            }
            #[cfg(feature = "testing")]
            sift_pg_debug1(c"scope handoff v3 complete".as_ptr());
            out.ok
        } else {
            pg_global::result(|| {
                sift_rs_f2b_lineage_plan_map_exec(SiftRsF2bLineagePlanMapExecArgs {
                    partmap: (&raw const old.partmap).cast(),
                    part_owner: (&raw const old.part_owner).cast(),
                    old_nparts: old.hdr.nparts,
                    old_total_g: old.hdr.total_granules,
                    old_max_gen: old.hdr.max_part_gen,
                    diff,
                    log: &log,
                    absorbed: absorbed.as_ptr().cast(),
                    read_bloom,
                    allow_extra: allow_extra_added,
                    map_holds_cb: lh_map_holds_cb,
                    out: &mut out,
                })
            });
            if out.ok {
                handoff_plan_fill(plan, &out);
            }
            out.ok
        };
        sift_f2s_lineage_free(&mut log);
        ok
    }
}
pub(crate) unsafe fn sift_f2s_lineage_apply_meta(
    old_ptr: *const SiftScopeMetaC,
    plan_ptr: *mut CScopeHandoffPlan,
    out_ptr: *mut SiftScopeMetaC,
) -> bool {
    unsafe {
        let (plan, old) = (&mut *plan_ptr, &*old_ptr);
        if !plan.is_v3 && plan.any_remapped {
            let mut sw = handoff_pool_open(
                &raw mut plan.remap_pool,
                &mut plan.has_remap_pool,
                sift_f2s_obj_limit(),
                plan.pool_budget,
            );
            sift_f2s_handoff_build_object(
                old_ptr.cast(),
                plan_ptr.cast(),
                ptr::null(),
                (&raw mut sw).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            let remapped_sec = sift_scpool_section(&raw const plan.remap_pool);
            if !sift_scope_meta_open_range(out_ptr, &remapped_sec, 0) {
                return false;
            }
            plan.has_remapped_meta = true;
            return true;
        }
        ptr::copy_nonoverlapping(old_ptr, out_ptr, 1);
        let out = &mut *out_ptr;
        out.hdr.nparts = plan.new_nparts;
        out.hdr.total_granules = plan.new_total_g;
        out.hdr.max_part_gen = plan.new_max_gen;
        if plan.is_v3 {
            out.part_dir = SiftScopeSectionC {
                p: plan.v3_part_dir.data,
                off: 0,
                len: plan.v3_part_dir.len as u64,
                read: ptr::null(),
                arg: ptr::null_mut(),
            };
            ptr::copy_nonoverlapping(
                plan.v3_part_dir.data.cast::<u8>(),
                (&raw mut out.root_v3).cast::<u8>(),
                size_of::<crate::f2::cube::abi::ScopeRootV3C>(),
            );
        } else {
            out.partmap = SiftScopeSectionC {
                p: plan.new_parts.cast(),
                off: 0,
                len: u64::from(plan.new_nparts) * (size_of::<CSiftScopePartMapEntry>() as u64),
                read: ptr::null(),
                arg: ptr::null_mut(),
            };
            if !plan.owners.is_null() {
                out.part_owner = SiftScopeSectionC {
                    p: plan.owners.cast(),
                    off: 0,
                    len: u64::from(plan.new_nparts) * 8,
                    read: ptr::null(),
                    arg: ptr::null_mut(),
                };
            }
        }
        if old.member_postings.len > 0 {
            out.member_postings = rewrite_handoff_section(
                &raw mut plan.mpost_pool,
                &mut plan.has_mpost_pool,
                plan.pool_budget,
                |sw| sift_f2s_handoff_rewrite_mpost(sw, old_ptr.cast(), plan_ptr.cast()),
            );
        }
        if old.ent_route.len > 0 {
            out.ent_route = rewrite_handoff_section(
                &raw mut plan.ent_route_pool,
                &mut plan.has_ent_route_pool,
                plan.pool_budget,
                |sw| {
                    sift_f2s_handoff_rewrite_ent_route(
                        sw,
                        (&raw const old.ent_route).cast(),
                        plan_ptr.cast(),
                    )
                },
            );
        }
        true
    }
}
unsafe fn rewrite_handoff_section(
    pool: *mut SiftScopePoolC,
    has_pool: &mut bool,
    pb: *mut CSiftScopePoolBudget,
    f: impl FnOnce(*mut crate::cube::abi::SiftScopeWriteC),
) -> SiftScopeSectionC {
    unsafe {
        let mut sw = handoff_pool_open(pool, has_pool, SIFT_SCOPE_POOL_INLINE, pb);
        f((&raw mut sw).cast());
        sift_scpool_section(pool)
    }
}
pub(crate) unsafe fn sift_f2s_lineage_compose_handoff(
    rel: *mut HostRel,
    old: *const SiftScopeMetaC,
    diff_ptr: *mut CSiftF2PartDiff,
    read_bloom: u64,
    plan_ptr: *mut CScopeHandoffPlan,
    handed_off: &mut SiftScopeMetaC,
) -> bool {
    unsafe {
        if !sift_f2s_lineage_plan_handoff(rel, old, diff_ptr, read_bloom, true, plan_ptr) {
            return false;
        }
        if !sift_f2s_lineage_apply_meta(old, plan_ptr, handed_off) {
            sift_f2s_lineage_plan_free(plan_ptr);
            return false;
        }
        let (plan, diff) = (&*plan_ptr, &mut *diff_ptr);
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
        true
    }
}
pub(crate) unsafe fn sift_f2s_lineage_try_handoff(
    storage: *const CSiftScopeStorage,
    rel: *mut HostRel,
    old_ptr: *const SiftScopeMetaC,
    diff: *const CSiftF2PartDiff,
    read_bloom: u64,
    sref: *mut CSiftManifestScopeRef,
    summary: *mut c_void,
) -> bool {
    unsafe {
        let mut plan: CScopeHandoffPlan = FromZeros::new_zeroed();
        let started = sift_pg_w4_maint_step_bytes();
        if !(sift_f2s_lineage_plan_handoff(rel, old_ptr, diff, read_bloom, false, &mut plan)) {
            return false;
        }
        if !sift_f2s_reserve_publication(storage.cast(), started) {
            *sref = CSiftManifestScopeRef::default();
            sift_f2s_lineage_plan_free(&mut plan);
            return true;
        }
        let mut rbudget = CSiftScopeRefreshBudget::default();
        let mut out: CScopeObjectOutput = FromZeros::new_zeroed();
        let mut new_hdr = SiftScopeMetaHeaderC::default();
        let (mut need_rewrite, old) = (false, &*old_ptr);
        {
            let mcxt = sift_host_current_mcxt();
            sift_f2s_refresh_budget_prepare(&mut rbudget, mcxt, sift_pg_w4_maint_mem_budget());
            sift_f2s_refresh_budget_attach(&mut rbudget, (&raw mut out).cast());
            out.pool.borrow_source = old.chunk_reader;
            let mut sw: CScopeWrite = FromZeros::new_zeroed();
            sw.append = Some(sift_scpool_write_cb);
            sw.arg = (&raw mut out.pool).cast();
            sw.borrow = (sift_scpool_borrow as *const u8).cast();
            sw.borrow_source = old.chunk_reader;
            sift_f2s_handoff_build_object(
                old_ptr.cast(),
                (&raw const plan).cast(),
                summary,
                (&raw mut sw).cast(),
                (&raw mut new_hdr).cast(),
                &mut need_rewrite,
            );
            if sift_f2s_publish_borrowed_object(SiftF2sPublishBorrowedObjectArgs {
                storage: storage.cast(),
                ord: old.hdr.scope_ord as i32,
                old: old_ptr.cast(),
                out: (&raw mut out).cast(),
                smeta_flags: new_hdr.flags,
                allow_borrow: !need_rewrite,
                sref,
                summary,
                started,
            }) {
                #[cfg(feature = "testing")]
                {
                    super::stats_test::sift_f2_scope_note_metadata_swap();
                    super::stats_test::sift_f2_scope_note_lineage_replay(u64::from(
                        plan.nproduced_added,
                    ));
                    sift_f2_scope_note(c"handoff".as_ptr(), false);
                }
            }
            sift_f2s_lineage_plan_free(&mut plan);
        }
        true
    }
}
