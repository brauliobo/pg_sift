pub use crate::f2::consts::{SIFT_MK_COMPACT_PART, SIFT_MK_SLAB_FLUSH};
use crate::f2::storage::abi::base::pg_free;
pub use crate::f2::storage::abi::consts::SIFT_MK_TAIL_SHRINK;
use crate::f2::storage::abi::structs::{
    CSiftCompactCut, CSiftF2Store, CSiftManifestRead, CSiftPartitionEntry,
};
use crate::f2::storage::compact::core::{sift_compact_dead_l0, sift_compact_l0_crowded_count};
use crate::f2::storage::compact::runner::part_io::sift_compact_neighbours_due;
use crate::f2::storage::root::pg_prims::VacReadGuard;
use crate::f2::storage::tier::vac::{
    SiftRsVacClassifyCompactReqArgs, sift_rs_vac_classify_compact_req,
};
pub use crate::host::sift_derived_base_has_derived;
pub use crate::host::sift_horizon_vacuum_read_begin;
pub use crate::host::{
    sift_f2_pace_pay, sift_f2_step_budget, sift_maint_here_available,
    sift_maint_note_tail_deferred, sift_maint_page_write_cost, sift_maint_set_cursor,
    sift_maint_skip, sift_maint_skip_until, sift_maint_stage, sift_maint_standby_blocks_tail,
    sift_maint_step_active, sift_maint_step_bytes, sift_maint_step_spent,
    sift_maint_worker_budget_bytes, sift_pacer_defer, sift_pacer_note_lock_yield,
    sift_standby_safe_horizon,
};
use crate::storage::compact::runner::pg_try::{
    CSiftCompactPolicy, part_l0_head, pg_try, run_pg_call_out,
};
use crate::storage::compact::runner::vac::req_plan_api::{
    SiftF2VacPlannedGroupsArgs, SiftF2VacRequestPartsArgs, sift_f2_maint_request,
    sift_f2_vac_planned_groups, sift_f2_vac_request_parts,
};
use crate::storage::compact::runner::vac::run_types::sift_f2_fold_due_raw;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};
pub use sift_f2_compact::vac::orch::{SIFT_MK_MERGE_PART, SIFT_MK_PEND_DEL_FOLD};
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::zero::FromZeros;
pub const SIFT_MK_TRACK_SEAL: c_int = 9;
pub use crate::abi::consts::{SIFT_TIER_P0, SIFT_TIER_P1, SIFT_TIER_P2};
#[cfg(feature = "testing")]
pub use crate::f2::storage::abi::consts::SIFT_MK_L0_SETTLE;
pub use crate::f2::storage::abi::consts::{SIFT_COMPACT_LIGHT, SIFT_MK_COMPACT_L2};
pub const SIFT_COMPACT_L0_FANOUT: u32 = 6;
pub use crate::f2::storage::abi::consts::SIFT_COL_DELTA_FOLD_MAX_PAGES;
/// C-ABI mirror of `SiftMaintCursor` (`src/core/maint/ffi.h`, 56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMaintCursor {
    pub key_lo: [u8; 40],
    pub retry: c_int,
    pub active: bool,
    pub rewind: bool,
    pub compact: u8,
    pub _pad: u8,
    pub compact_part: u64,
}
pub unsafe fn sift_rs_vac_policy_and_job(
    raw_l0_threshold: c_int,
    raw_dead_scale: f64,
    pct: c_int,
    maint_kind: c_int,
    l0_out: *mut c_int,
    scale_out: *mut f64,
    job_out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    let (thr, sc) = sift_f2_compact::vac::orch::resolve_compact_policy(
        raw_l0_threshold,
        raw_dead_scale,
        pct,
        10,
    );
    unsafe {
        sift_pg_base::guard::write_opt(l0_out, thr);
        sift_pg_base::guard::write_opt(scale_out, sc);
        if !job_out.is_null() {
            *job_out = sift_f2_compact::vac::orch::maint_job_of(maint_kind);
        }
    }
    Ok(())
}
pub const SIFT_COL_DELTA_HIGH_FOLD_PAGES: u32 = 64;
pub use crate::f2::consts::SIFT_MSTEP_DONE;
pub use crate::f2::storage::abi::consts::{
    SIFT_COMPAT_PACK_OWNERS, SIFT_F2_HOST_INDEX, SIFT_META_FLAG_DELETES_HEARD,
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_SLAB_ABSENT,
};
pub use sift_f2_compact::vac::orch::SIFT_JOB_MERGE;
/// C-ABI mirror of `SiftMaintClaim` (`src/core/maint/ffi.h`, 192 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMaintClaim {
    pub _head: [u8; 8],
    pub db: u32,
    pub rel: u32,
    pub kind: c_int,
    pub tier: c_int,
    pub part_id: u64,
    pub _pad0: [u8; 8],
    pub enqueued_at: i64,
    pub _pad1: [u8; 8],
    pub cursor: CSiftMaintCursor,
    pub part_key: [u8; 40],
    pub _tail: [u8; 40],
}
sift_pg_base::from_zeros!(CSiftMaintClaim);
pub use crate::storage::compact::runner::rust_deps::CSiftFsmQuarantinePeek;
const _: () = assert!(size_of::<CSiftMaintClaim>() == 192);
const _: () = assert!(size_of::<CSiftFsmQuarantinePeek>() == 56);
#[derive(Debug)]
pub struct MaintHostCtx {
    pub rel: *mut HostRel,
    pub store: *const CSiftF2Store,
    pub claim: *const CSiftMaintClaim,
    pub flush_entries: *const CSiftPartitionEntry,
    pub horizon: u64,
    pub cut: CSiftCompactCut,
    pub cx: *mut HostMemCtx,
    pub plan: *mut HostMemCtx,
    pub caller: *mut HostMemCtx,
    pub keep_dead: bool,
    pub backpressure: bool,
    pub vac_read_active: bool,
}
pub use crate::f2::storage::compact::runner::drop_api::{
    sift_f2_scope_refresh, sift_manifest_read_parts,
};
pub use crate::f2::storage::compact::runner::f2cv_vac_op::sift_manifest_read_range;
pub use crate::host::{sift_f2_scope_request_refresh, sift_f2_scoped};
pub use crate::storage::compact::runner::rust_deps::{
    sift_compact_pack_tails, sift_f2_track_seal_step, sift_fsm_quarantine_backpressure,
    sift_l0_slab_due, sift_manifest_find_entry, sift_manifest_read_leaf_from,
    sift_pend_del_worker_ready, sift_plan_cache_l0_count,
};
pub use crate::storage::compact::runner::rust_deps::{
    sift_del_bulk, sift_f2_store_open, sift_fsm_quarantine_peek, sift_fsm_reclaim_maintenance,
    sift_fsm_stats_fast,
};
#[inline]
pub unsafe fn sift_f2s_bridge_prune(rel: *mut HostRel) {
    unsafe { crate::host::sift_f2s_bridge_prune(rel) };
}
pub use crate::f2::storage::col_delta::pg_op::sift_col_track_on;
#[inline]
pub unsafe fn sift_col_meta_note_ok(rel: *mut HostRel, job: c_int, start: i64, is_flush: bool) {
    unsafe {
        crate::f2::storage::root::rel::meta_ops::sift_col_meta_note_ok(rel, job, start, is_flush)
    };
}
pub use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2v_keeps_dead, sift_f2v_maint_read_all, sift_f2v_maint_read_claim,
    sift_f2v_maint_ring_swap, sift_f2v_now_us, sift_f2v_policy_raw, sift_f2v_rel_id,
    sift_f2v_rel_indisvalid, sift_f2v_rel_is_index, sift_f2v_tail_tier,
};
#[cfg(feature = "testing")]
pub use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2v_settle_log_after, sift_f2v_settle_log_before,
};
pub use crate::storage::compact::runner::vac::pg_leaves::{
    sift_f2v_meta_compat_flags, sift_f2v_meta_read, sift_f2v_read_col_delta_anchor,
};
pub unsafe extern "C" fn sift_f2_compact_policy(rel: *mut HostRel) -> CSiftCompactPolicy {
    unsafe {
        let (mut p, mut pct) = (CSiftCompactPolicy::default(), 0);
        sift_f2v_policy_raw(rel, &mut p.l0_threshold, &mut p.dead_scale, &mut pct);
        pg_result(rel, || {
            sift_rs_vac_policy_and_job(
                p.l0_threshold,
                p.dead_scale,
                pct,
                0,
                &mut p.l0_threshold,
                &mut p.dead_scale,
                ptr::null_mut(),
            )
        });
        p
    }
}
pub unsafe fn l0_threshold(rel: *mut HostRel) -> u32 {
    let t = unsafe { sift_f2_compact_policy(rel).l0_threshold };
    if t > 0 {
        t as u32
    } else {
        SIFT_COMPACT_L0_FANOUT
    }
}
pub unsafe extern "C" fn sift_f2_l0_crowded(rel: *mut HostRel) -> bool {
    unsafe {
        let mut n = 0u32;
        let l0 = sift_plan_cache_l0_count(rel, &mut n);
        sift_compact_l0_crowded_count(l0, n)
    }
}
pub unsafe fn single_dead_l0(rel: *mut HostRel, e: *const CSiftPartitionEntry) -> bool {
    unsafe {
        if (*e).l0_count != 1 || (*e).total_dead == 0 {
            return false;
        }
        run_pg_call_out(rel, false, || {
            let _vac = VacReadGuard::begin(rel)?;
            pg_try(move || {
                let mut fresh: CSiftPartitionEntry = FromZeros::new_zeroed();
                let mut due = false;
                if sift_manifest_find_entry(rel, (*e).part_id, (*e).key_lo.as_ptr(), &mut fresh)
                    && fresh.l0_count == 1
                {
                    let mut nparts: c_int = 0;
                    let parts = sift_manifest_read_parts(rel, &fresh, &mut nparts);
                    let scale = sift_f2_compact_policy(rel).dead_scale;
                    for i in 0..nparts.max(0) as usize {
                        if due {
                            break;
                        }
                        due = sift_compact_dead_l0(parts.add(i).cast(), scale);
                    }
                    pg_free(parts);
                }
                due
            })
        })
    }
}
pub unsafe fn sift_f2_fold_pages(rel: *mut HostRel, e: *const CSiftPartitionEntry) -> u32 {
    unsafe {
        if ((*e).flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 {
            return 0;
        }
        let (mut npages, mut flags, mut _head) = (0u32, 0u16, 0u32);
        sift_f2v_read_col_delta_anchor(rel, e, &mut npages, &mut flags, &mut _head);
        if sift_f2_fold_due_raw(rel, npages, flags, (*e).total_bytes) {
            npages
        } else {
            0
        }
    }
}
pub unsafe fn sift_f2_vac_has_high_cd(rel: *mut HostRel, e: *const CSiftPartitionEntry) -> bool {
    unsafe { sift_f2_fold_pages(rel, e) >= SIFT_COL_DELTA_HIGH_FOLD_PAGES }
}
pub unsafe fn partition_dead_due(rel: *mut HostRel, e: *const CSiftPartitionEntry) -> bool {
    unsafe {
        let (dead, rows) = ((*e).total_dead, (*e).total_rows);
        dead > 0 && (dead as f64) / (rows as f64) >= sift_f2_compact_policy(rel).dead_scale
    }
}
pub unsafe fn sift_f2_vac_request_compact(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    planned: bool,
) -> bool {
    unsafe {
        let keep_dead = sift_f2v_keeps_dead(rel);
        let l0_thr = l0_threshold(rel);
        let sdl0 = !keep_dead && single_dead_l0(rel, e);
        let pdd = !keep_dead && partition_dead_due(rel, e);
        let cdp = sift_f2_fold_pages(rel, e);
        let (mut cls, mut urg) = (0, 0u32);
        pg_result(rel, || {
            sift_rs_vac_classify_compact_req(SiftRsVacClassifyCompactReqArgs {
                l0_count: u32::from((*e).l0_count),
                l0_threshold: l0_thr,
                keep_dead,
                single_dead_l0: sdl0,
                partition_dead_due: pdd,
                cdpages: cdp,
                cd_fold_max_pages: SIFT_COL_DELTA_FOLD_MAX_PAGES,
                planned,
                class_out: &mut cls,
                urgency_out: &mut urg,
            })
        });
        match cls {
            1 => sift_f2_vac_request_parts(
                rel,
                SIFT_MK_COMPACT_PART,
                SIFT_TIER_P0,
                urg,
                (*e).part_id,
                (*e).key_lo.as_ptr(),
                SiftF2VacRequestPartsArgs {
                    wake_backoff: true,
                    horizon: 0,
                },
            ),
            2 => sift_f2_vac_request_parts(
                rel,
                SIFT_MK_COMPACT_PART,
                SIFT_TIER_P1,
                urg,
                (*e).part_id,
                (*e).key_lo.as_ptr(),
                SiftF2VacRequestPartsArgs {
                    wake_backoff: true,
                    horizon: 0,
                },
            ),
            3 => sift_f2_vac_request_parts(
                rel,
                SIFT_MK_COMPACT_PART,
                SIFT_TIER_P1,
                0,
                (*e).part_id,
                (*e).key_lo.as_ptr(),
                SiftF2VacRequestPartsArgs {
                    wake_backoff: false,
                    horizon: 0,
                },
            ),
            4 => sift_f2_vac_request_parts(
                rel,
                SIFT_MK_COMPACT_L2,
                SIFT_TIER_P2,
                0,
                (*e).part_id,
                (*e).key_lo.as_ptr(),
                SiftF2VacRequestPartsArgs {
                    wake_backoff: false,
                    horizon: 0,
                },
            ),
            _ => true,
        }
    }
}
pub unsafe fn partition_compact_due(
    rel: *mut HostRel,
    store: *const CSiftF2Store,
    e: *const CSiftPartitionEntry,
    horizon: u64,
    cut: CSiftCompactCut,
    keep_dead: bool,
    kind: *mut c_int,
) -> bool {
    unsafe {
        run_pg_call_out(rel, false, || {
            let _vac = VacReadGuard::begin(rel)?;
            pg_try(move || {
                let mut fresh: CSiftPartitionEntry = FromZeros::new_zeroed();
                let mut l2_groups: c_int = 0;
                if sift_manifest_find_entry(rel, (*e).part_id, (*e).key_lo.as_ptr(), &mut fresh)
                    && sift_f2_vac_planned_groups(SiftF2VacPlannedGroupsArgs {
                        rel,
                        spec: &(*store).spec,
                        e: &fresh,
                        horizon,
                        cut,
                        keep_dead,
                        mode: SIFT_COMPACT_LIGHT,
                        compact: 0,
                        settle: ptr::null_mut(),
                        l2_groups: &mut l2_groups,
                    }) > 0
                {
                    *kind = SIFT_MK_COMPACT_PART;
                    return true;
                }
                if l2_groups > 0 {
                    *kind = SIFT_MK_COMPACT_L2;
                    return true;
                }
                false
            })
        })
    }
}
pub unsafe extern "C" fn sift_f2_maint_note_parts(
    rel: *mut HostRel,
    entries: *const CSiftPartitionEntry,
    n: c_int,
    after_fold: bool,
) {
    unsafe {
        for i in 0..n.max(0) as usize {
            let e = entries.add(i);
            let _ = sift_f2_vac_request_compact(rel, e, false);
            if after_fold && part_l0_head(rel, e) != INVALID_BLOCK_NUMBER {
                let _ = sift_f2_maint_request(
                    rel,
                    SIFT_MK_SLAB_FLUSH,
                    (*e).part_id,
                    (*e).key_lo.as_ptr(),
                );
            }
        }
    }
}
pub unsafe extern "C" fn sift_f2_request_tail_if_due(rel: *mut HostRel) -> bool {
    unsafe {
        let tier = sift_f2v_tail_tier(rel);
        let urgent = tier == SIFT_TIER_P1;
        tier < 0
            || sift_f2_vac_request_parts(
                rel,
                SIFT_MK_TAIL_SHRINK,
                tier,
                if urgent { 5000 } else { 0 },
                0,
                ptr::null(),
                SiftF2VacRequestPartsArgs {
                    wake_backoff: urgent,
                    horizon: 0,
                },
            )
    }
}
pub unsafe fn sift_f2_maint_queue_rewrites(
    rel: *mut HostRel,
    mr: *const CSiftManifestRead,
    backpressure: bool,
) -> bool {
    unsafe {
        let mut ok = true;
        if !backpressure && sift_compact_neighbours_due(mr.cast()) {
            ok = sift_f2_maint_request(rel, SIFT_MK_MERGE_PART, 0, ptr::null());
        }
        if sift_f2_scoped(rel) {
            ok &= sift_f2_scope_request_refresh(rel);
        }
        if !backpressure {
            ok &= sift_f2_request_tail_if_due(rel);
        }
        ok
    }
}
