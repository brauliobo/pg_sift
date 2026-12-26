#![allow(unused_imports)]
//! Direct C-ABI entrypoints & `vac_maint_op_try` dispatcher replacing `src/col/f2/vacuum/maint.c` (808 C LOC).

pub(crate) use crate::f2c_preagg_derived_ffi::pdl_pg::derived_am::sift_derived_base_has_derived;
pub(crate) use crate::maint_pg_ffi::pace_crash::sift_f2_pace_pay;
pub(crate) use crate::maint_pg_ffi::pace_crash::sift_f2_step_budget;
pub(crate) use crate::maint_pg_ffi::pace_crash::sift_maint_standby_blocks_tail;
pub(crate) use crate::maint_pg_ffi::pace_crash::sift_standby_safe_horizon;
pub(crate) use crate::maint_pg_ffi::pacer::sift_maint_worker_budget_bytes;
pub(crate) use crate::maint_pg_ffi::pacer::sift_pacer_defer;
pub(crate) use crate::maint_pg_ffi::pacer::sift_pacer_note_lock_yield;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_here_available;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_note_tail_deferred;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_page_write_cost;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_set_cursor;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_skip;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_skip_until;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_stage;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_step_active;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_step_bytes;
pub(crate) use crate::maint_pg_ffi::runtime::sift_maint_step_spent;
pub(crate) use crate::r3_core_ffi::crt::runtime::sift_horizon_vacuum_read_begin;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;

use crate::f2_derived_compact_ffi::compact::{
    sift_compact_dead_l0, sift_compact_l0_crowded_count, sift_compact_light_maybe,
};
use crate::f2d_storage_ffi::abi::{
    pg_alloc, pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_delete, sift_f2d_mcxt_reset,
    sift_f2d_mcxt_switch,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftCompactCut, CSiftF2Store, CSiftManifestRead, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::compact_core_ffi::ext::{
    sift_compact_merge_due, sift_compact_merge_neighbours, sift_compact_neighbours_due,
};
use crate::f2d_storage_ffi::pg_prims::VacReadGuard;
use crate::f2d_storage_ffi::prune_ffi::sift_f2_store_cut;
use crate::f2d_storage_ffi::vac_orch_ffi::{
    CSiftMaintCursor, CW14MaintStepIn, CW14VacOp, sift_rs_vac_maint_step, sift_rs_vac_note_flushes,
    sift_rs_vac_policy_and_job,
};
use crate::f2d_storage_ffi::vac_req_seal_ffi::sift_f2_vac_seal_parts;
use crate::r3_col_ffi::compress::sift_colz_cctx_release;
use crate::r3_core_ffi::horizon::sift_horizon_vacuum_read_end;
use crate::r3_core_ffi::memtrack::sift_mem_release_os;
use crate::r3_core_ffi::worker::sift_worker_paced;
use crate::r3_f2_gp_ffi::l0_ffi::l0_api::sift_l0_slab_flush_at;
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2_pc_ffi::tier_vac_ffi::sift_rs_vac_classify_compact_req;

use super::pg_try::{
    CSiftCompactPolicy, part_l0_head, pg_try, pg_try_void, run_pg_call, run_pg_call_out,
};
use super::vac_req_plan_api::{
    sift_f2_maint_request, sift_f2_maint_request_settle, sift_f2_maint_request_tier,
    sift_f2_vac_planned_groups, sift_f2_vac_request_parts,
};
use super::vac_run_api::{
    CSiftColMeta, CSiftFsmStats, CSiftSlabDue, sift_f2_fold_due_raw, sift_f2_vac_compact_partition,
    sift_f2_vac_fold_high_cd, sift_f2_vac_shrink_tail,
};

pub(crate) const SIFT_MK_SLAB_FLUSH: c_int = 1;
pub(crate) const SIFT_MK_PEND_DEL_FOLD: c_int = 2;
pub(crate) const SIFT_MK_COMPACT_PART: c_int = 3;
pub(crate) const SIFT_MK_MERGE_PART: c_int = 7;
pub(crate) use crate::f2::storage::abi::consts::SIFT_MK_TAIL_SHRINK;
pub(crate) const SIFT_MK_TRACK_SEAL: c_int = 9;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_TIER_P0;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_TIER_P1;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_TIER_P2;
pub(crate) use crate::f2::storage::abi::consts::SIFT_COMPACT_LIGHT;
pub(crate) use crate::f2::storage::abi::consts::SIFT_MK_COMPACT_L2;
pub(crate) use crate::f2::storage::abi::consts::SIFT_MK_L0_SETTLE;
pub(crate) const SIFT_COMPACT_L0_FANOUT: u32 = 6;
pub(crate) use crate::f2::storage::abi::consts::SIFT_COL_DELTA_FOLD_MAX_PAGES;
pub(crate) const SIFT_COL_DELTA_HIGH_FOLD_PAGES: u32 = 64;
pub(crate) use crate::f2::storage::abi::consts::SIFT_COMPAT_PACK_OWNERS;
pub(crate) use crate::f2::storage::abi::consts::SIFT_F2_HOST_INDEX;
pub(crate) use crate::f2::storage::abi::consts::SIFT_META_FLAG_DELETES_HEARD;
pub(crate) use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;
pub(crate) use crate::f2::storage::abi::consts::SIFT_SLAB_ABSENT;
pub(crate) const SIFT_MSTEP_DONE: c_int = 0;
pub(crate) const SIFT_JOB_MERGE: c_int = 2;

/// C-ABI mirror of `SiftMaintClaim` (`src/core/maint/sched.h`, 192 bytes).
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

pub(crate) use super::rust_deps::CSiftFsmQuarantinePeek;

const _: () = assert!(size_of::<CSiftMaintClaim>() == 192);
const _: () = assert!(size_of::<CSiftFsmQuarantinePeek>() == 56);

pub(crate) struct MaintHostCtx {
    pub(crate) rel: *mut c_void,
    pub(crate) store: *const CSiftF2Store,
    pub(crate) claim: *const CSiftMaintClaim,
    pub(crate) flush_entries: *const CSiftPartitionEntry,
    pub(crate) horizon: u64,
    pub(crate) cut: CSiftCompactCut,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) plan: *mut HostMemCtx,
    pub(crate) caller: *mut HostMemCtx,
    pub(crate) keep_dead: bool,
    pub(crate) backpressure: bool,
    pub(crate) vac_read_active: bool,
}

pub(crate) use super::rust_deps::{
    sift_compact_pack_tails, sift_del_bulk, sift_f2_store_open, sift_f2_track_seal_step,
    sift_fsm_quarantine_backpressure, sift_fsm_quarantine_peek, sift_fsm_reclaim_maintenance,
    sift_fsm_stats_fast, sift_l0_slab_due, sift_manifest_find_entry, sift_manifest_read_leaf_from,
    sift_pend_del_worker_ready, sift_plan_cache_l0_count,
};

#[inline]
pub(crate) unsafe fn sift_manifest_read_parts(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    np_out: *mut c_int,
) -> *mut CSiftPartDesc {
    unsafe {
        crate::f2::storage::compact::exec_core::drop_api::sift_manifest_read_parts(rel, e, np_out)
    }
}

#[inline]
pub(crate) unsafe fn sift_manifest_read_range(
    rel: *mut c_void,
    lo: *const u8,
    hi: *const u8,
) -> CSiftManifestRead {
    unsafe {
        crate::f2::storage::compact::exec_core::drop_api::sift_manifest_read_range(rel, lo, hi)
    }
}

#[inline]
pub(crate) unsafe fn sift_f2_scoped(rel: *mut c_void) -> bool {
    unsafe { crate::f2::scope::store::scope_open_rt::sift_f2_scoped(rel) }
}

#[inline]
pub(crate) unsafe fn sift_f2_scope_refresh(rel: *mut c_void) -> c_int {
    unsafe { crate::f2::scope::store::refresh_main_rt::sift_f2_scope_refresh(rel) }
}

#[inline]
pub(crate) unsafe fn sift_f2_scope_request_refresh(rel: *mut c_void) -> bool {
    unsafe { crate::f2::scope::store::ops_api::sift_f2_scope_request_refresh(rel) }
}

#[inline]
pub(crate) unsafe fn sift_f2s_bridge_prune(rel: *mut c_void) {
    unsafe { crate::f2::scope::store::bridge_rt::sift_f2s_bridge_prune(rel) };
}

#[inline]
pub(crate) unsafe fn sift_col_track_on(rel: *mut c_void) -> bool {
    unsafe { crate::r3_f1_bm_ffi::root::rowkey::sift_col_track_on(rel) }
}

#[inline]
pub(crate) unsafe fn sift_col_meta_note_ok(
    rel: *mut c_void,
    job: c_int,
    start: i64,
    is_flush: bool,
) {
    unsafe {
        crate::f2::storage::root::rel::meta_ops::sift_col_meta_note_ok(rel, job, start, is_flush)
    };
}
pub(crate) use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::{
    sift_f2v_keeps_dead, sift_f2v_maint_read_all, sift_f2v_maint_read_claim,
    sift_f2v_maint_ring_swap, sift_f2v_now_us, sift_f2v_policy_raw, sift_f2v_rel_id,
    sift_f2v_rel_indisvalid, sift_f2v_rel_is_index, sift_f2v_tail_tier,
};
#[cfg(feature = "testing")]
pub(crate) use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::{
    sift_f2v_settle_log_after, sift_f2v_settle_log_before,
};

pub(crate) use super::vac_pg_leaves::{
    sift_f2v_meta_compat_flags, sift_f2v_meta_read, sift_f2v_read_col_delta_anchor,
};

/// # Safety
/// `rel` must be a valid open `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_compact_policy(rel: *mut c_void) -> CSiftCompactPolicy {
    // SAFETY: zero live `Drop` locals across `pg_rs_call`.
    unsafe {
        let mut p = CSiftCompactPolicy::default();
        let mut pct = 0;
        sift_f2v_policy_raw(rel, &mut p.l0_threshold, &mut p.dead_scale, &mut pct);
        pg_rs_call(rel, |eb| {
            sift_rs_vac_policy_and_job(
                p.l0_threshold,
                p.dead_scale,
                pct,
                0,
                &mut p.l0_threshold,
                &mut p.dead_scale,
                ptr::null_mut(),
                eb,
            )
        });
        p
    }
}

unsafe fn l0_threshold(rel: *mut c_void) -> u32 {
    // SAFETY: reads policy l0 threshold with default fallback.
    let t = unsafe { sift_f2_compact_policy(rel).l0_threshold };
    if t > 0 {
        t as u32
    } else {
        SIFT_COMPACT_L0_FANOUT
    }
}

/// # Safety
/// `rel` must be a valid open `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_l0_crowded(rel: *mut c_void) -> bool {
    // SAFETY: queries plan cache L0 count and compares against crowding threshold.
    unsafe {
        let mut n = 0u32;
        let l0 = sift_plan_cache_l0_count(rel, &mut n);
        sift_compact_l0_crowded_count(l0, n)
    }
}

pub(crate) unsafe fn single_dead_l0(rel: *mut c_void, e: *const CSiftPartitionEntry) -> bool {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        if (*e).l0_count != 1 || (*e).total_dead == 0 {
            return false;
        }
        run_pg_call_out(rel, false, || {
            let _vac = VacReadGuard::begin(rel)?;
            pg_try(move || {
                let mut fresh: CSiftPartitionEntry = zeroed();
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
                    pg_free(parts.cast());
                }
                due
            })
        })
    }
}

/// # Safety
/// `rel` and `e` must be valid.
pub(crate) unsafe fn sift_f2_fold_pages(rel: *mut c_void, e: *const CSiftPartitionEntry) -> u32 {
    // SAFETY: reads col_delta anchor and returns npages if fold is due.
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

/// # Safety
/// `rel` and `e` must be valid.
pub(crate) unsafe fn sift_f2_vac_has_high_cd(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
) -> bool {
    // SAFETY: compares fold pages against high threshold.
    unsafe { sift_f2_fold_pages(rel, e) >= SIFT_COL_DELTA_HIGH_FOLD_PAGES }
}

pub(crate) unsafe fn partition_dead_due(rel: *mut c_void, e: *const CSiftPartitionEntry) -> bool {
    // SAFETY: compares partition dead fraction against policy `dead_scale`.
    unsafe {
        let dead = (*e).total_dead;
        let rows = (*e).total_rows;
        dead > 0 && (dead as f64) / (rows as f64) >= sift_f2_compact_policy(rel).dead_scale
    }
}

/// # Safety
/// `rel` and `e` must be valid.
pub(crate) unsafe fn sift_f2_vac_request_compact(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    planned: bool,
) -> bool {
    // SAFETY: classifies compact request urgency and enqueues if due.
    unsafe {
        let keep_dead = sift_f2v_keeps_dead(rel);
        let l0_thr = l0_threshold(rel);
        let sdl0 = !keep_dead && single_dead_l0(rel, e);
        let pdd = !keep_dead && partition_dead_due(rel, e);
        let cdp = sift_f2_fold_pages(rel, e);
        let (mut cls, mut urg) = (0, 0u32);
        pg_rs_call(rel, |eb| {
            sift_rs_vac_classify_compact_req(
                u32::from((*e).l0_count),
                l0_thr,
                keep_dead,
                sdl0,
                pdd,
                cdp,
                SIFT_COL_DELTA_FOLD_MAX_PAGES,
                planned,
                &mut cls,
                &mut urg,
                eb,
            )
        });
        match cls {
            1 => sift_f2_vac_request_parts(
                rel,
                SIFT_MK_COMPACT_PART,
                SIFT_TIER_P0,
                urg,
                (*e).part_id,
                (*e).key_lo.as_ptr(),
                true,
                0,
            ),
            2 => sift_f2_vac_request_parts(
                rel,
                SIFT_MK_COMPACT_PART,
                SIFT_TIER_P1,
                urg,
                (*e).part_id,
                (*e).key_lo.as_ptr(),
                true,
                0,
            ),
            3 => sift_f2_vac_request_parts(
                rel,
                SIFT_MK_COMPACT_PART,
                SIFT_TIER_P1,
                0,
                (*e).part_id,
                (*e).key_lo.as_ptr(),
                false,
                0,
            ),
            4 => sift_f2_vac_request_parts(
                rel,
                SIFT_MK_COMPACT_L2,
                SIFT_TIER_P2,
                0,
                (*e).part_id,
                (*e).key_lo.as_ptr(),
                false,
                0,
            ),
            _ => true,
        }
    }
}

pub(crate) unsafe fn partition_compact_due(
    rel: *mut c_void,
    store: *const CSiftF2Store,
    e: *const CSiftPartitionEntry,
    horizon: u64,
    cut: CSiftCompactCut,
    keep_dead: bool,
    kind: *mut c_int,
) -> bool {
    // SAFETY: checks whether light or L2 compaction is due under `VacReadGuard`.
    unsafe {
        run_pg_call_out(rel, false, || {
            let _vac = VacReadGuard::begin(rel)?;
            pg_try(move || {
                let mut fresh: CSiftPartitionEntry = zeroed();
                let mut l2_groups: c_int = 0;
                if sift_manifest_find_entry(rel, (*e).part_id, (*e).key_lo.as_ptr(), &mut fresh)
                    && sift_f2_vac_planned_groups(
                        rel,
                        &(*store).spec,
                        &fresh,
                        horizon,
                        cut,
                        keep_dead,
                        SIFT_COMPACT_LIGHT,
                        0,
                        ptr::null_mut(),
                        &mut l2_groups,
                    ) > 0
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

/// # Safety
/// `rel` and `entries` (`n` items) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_maint_note_parts(
    rel: *mut c_void,
    entries: *const CSiftPartitionEntry,
    n: c_int,
    after_fold: bool,
) {
    // SAFETY: requests compaction and optional slab flush for each entry.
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

/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_request_tail_if_due(rel: *mut c_void) -> bool {
    // SAFETY: checks `tail_tier` and enqueues tail shrink if due.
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
                urgent,
                0,
            )
    }
}

/// # Safety
/// `rel` and `mr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_maint_queue_rewrites(
    rel: *mut c_void,
    mr: *const CSiftManifestRead,
    backpressure: bool,
) -> bool {
    // SAFETY: queues neighbour merge, scope refresh, and tail shrink if due.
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

pub(crate) use super::vac_maint_ops::vac_maint_op_try;

/// `rel` and `entries` (`n` items) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_maint_note_flushes(
    rel: *mut c_void,
    entries: *const CSiftPartitionEntry,
    n: c_int,
) {
    // SAFETY: zero live `Drop` locals across `pg_rs_call`.
    unsafe {
        if !sift_maint_here_available() {
            return;
        }
        let store = sift_f2_store_open(rel);
        let cut_raw = sift_f2_store_cut(store.cast());
        let cut: CSiftCompactCut = ptr::read((&raw const cut_raw).cast());
        let mut hctx = MaintHostCtx {
            rel,
            store,
            claim: ptr::null(),
            flush_entries: entries,
            horizon: 0,
            cut,
            cx: ptr::null_mut(),
            plan: ptr::null_mut(),
            caller: ptr::null_mut(),
            keep_dead: sift_f2v_keeps_dead(rel),
            backpressure: false,
            vac_read_active: false,
        };
        sift_f2_maint_note_parts(rel, entries, n, false);
        let l0_thr = l0_threshold(rel);
        let settle_min = if sift_derived_base_has_derived(rel) {
            1u32
        } else {
            2u32
        };
        let mut waits = false;
        pg_rs_call(rel, |eb| {
            sift_rs_vac_note_flushes(
                (&raw mut hctx).cast(),
                entries,
                n,
                l0_thr,
                settle_min,
                &mut waits,
                eb,
            )
        });
        if waits && sift_f2_l0_crowded(rel) {
            let _ = sift_f2_maint_request(rel, SIFT_MK_COMPACT_PART, 0, ptr::null());
        }
    }
}

/// # Safety
/// `rel` must be a valid open `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_rescan_rel(rel: *mut c_void) {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        run_pg_call(rel, || {
            let mut meta: CSiftColMeta = zeroed();
            let mp = &raw mut meta;
            pg_try_void(move || sift_f2v_meta_read(rel, mp))?;
            let index = sift_f2v_rel_is_index(rel);
            if (index && !sift_f2v_rel_indisvalid(rel))
                || (meta.manifest_version <= 1 && meta.total_rows == 0 && meta.total_dead == 0)
            {
                return Ok(());
            }
            {
                let _vac = VacReadGuard::begin(rel)?;
                pg_try_void(move || {
                    let mr = sift_f2v_maint_read_all(rel);
                    let horizon = sift_standby_safe_horizon(rel, false);
                    for i in 0..mr.n.max(0) as usize {
                        let e = mr.entries.add(i);
                        if sift_l0_slab_due(rel, e, horizon).state != SIFT_SLAB_ABSENT {
                            let _ = sift_f2_maint_request(
                                rel,
                                SIFT_MK_SLAB_FLUSH,
                                (*e).part_id,
                                (*e).key_lo.as_ptr(),
                            );
                        }
                        if sift_pend_del_worker_ready(rel, e, true) {
                            let _ = sift_f2_maint_request(
                                rel,
                                SIFT_MK_PEND_DEL_FOLD,
                                (*e).part_id,
                                (*e).key_lo.as_ptr(),
                            );
                        }
                        let _ = sift_f2_vac_request_compact(rel, e, false);
                    }
                    let _ = sift_f2_maint_queue_rewrites(
                        rel,
                        &mr,
                        sift_fsm_quarantine_backpressure(rel),
                    );
                    pg_free(mr.entries.cast());
                })?;
            }
            let sflags = meta.state_flags;
            pg_try_void(move || {
                if index && sift_col_track_on(rel) && (sflags & SIFT_META_FLAG_DELETES_HEARD) == 0 {
                    let _ = sift_f2_maint_request(rel, SIFT_MK_TRACK_SEAL, 0, ptr::null());
                }
            })
        });
    }
}

/// # Safety
/// `rel` and `claim` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_maint_step(
    rel: *mut c_void,
    claim: *const CSiftMaintClaim,
) -> c_int {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        run_pg_call_out(rel, SIFT_MSTEP_DONE, || {
            let store = pg_try(move || sift_f2_store_open(rel))?;
            let index = (*(*store).host).host_kind == SIFT_F2_HOST_INDEX;
            let caller = sift_f2d_current_mcxt();
            let (cx, plan) = pg_try(move || {
                let c1 = sift_mem_allocset_create(caller, c"sift compaction".as_ptr());
                let c2 = sift_mem_allocset_create(caller, c"sift compaction plan".as_ptr());
                (c1, c2)
            })?;
            let mut prev_ring: *mut c_void = ptr::null_mut();
            sift_f2v_maint_ring_swap(true, &mut prev_ring);
            let start = sift_f2v_now_us();
            let horizon = pg_try(move || sift_standby_safe_horizon(rel, false))?;
            let cut_raw = sift_f2_store_cut(store.cast());
            let cut: CSiftCompactCut = ptr::read((&raw const cut_raw).cast());
            let keep_dead = sift_f2v_keeps_dead(rel);
            let l0_thr = pg_try(move || l0_threshold(rel))?;
            let mut hctx = MaintHostCtx {
                rel,
                store,
                claim,
                flush_entries: ptr::null(),
                horizon,
                cut,
                cx,
                plan,
                caller,
                keep_dead,
                backpressure: false,
                vac_read_active: false,
            };
            let cl = &*claim;
            let in_ctx = CW14MaintStepIn {
                kind: cl.kind,
                tier: cl.tier,
                db: cl.db,
                l0_threshold: l0_thr,
                part_id: cl.part_id,
                enqueued_at: cl.enqueued_at,
                budget: sift_f2_step_budget(),
                started_bytes: sift_maint_step_bytes(),
                cursor: cl.cursor,
                is_index: index,
                indisvalid: if index {
                    sift_f2v_rel_indisvalid(rel)
                } else {
                    true
                },
                keep_dead,
                vacuum_truncate: (*store).opts.vacuum_truncate,
                worker_paced: sift_worker_paced(),
                _pad: [0; 3],
            };
            struct MaintStepGuard {
                rel: *mut c_void,
                vac_active: *mut bool,
                prev_ring: *mut c_void,
                caller: *mut HostMemCtx,
                plan: *mut HostMemCtx,
                cx: *mut HostMemCtx,
            }
            impl Drop for MaintStepGuard {
                fn drop(&mut self) {
                    // SAFETY: mirrors `PG_FINALLY` in `sift_f2_maint_step`.
                    unsafe {
                        if *self.vac_active {
                            sift_horizon_vacuum_read_end(self.rel);
                        }
                        let mut pr = self.prev_ring;
                        sift_f2v_maint_ring_swap(false, &mut pr);
                        sift_f2d_mcxt_switch(self.caller);
                        sift_colz_cctx_release();
                        sift_f2d_mcxt_delete(self.plan);
                        sift_f2d_mcxt_delete(self.cx);
                    }
                }
            }
            let (mut step, mut job) = (SIFT_MSTEP_DONE, SIFT_JOB_MERGE);
            let (mut standby_skipped, mut note_ok) = (false, false);
            {
                let _fin = MaintStepGuard {
                    rel,
                    vac_active: &raw mut hctx.vac_read_active,
                    prev_ring,
                    caller,
                    plan,
                    cx,
                };
                let mut eb = sift_abi::SiftErrBuf::default();
                let st = sift_rs_vac_maint_step(
                    (&raw mut hctx).cast(),
                    &in_ctx,
                    &mut step,
                    &mut job,
                    &mut standby_skipped,
                    &mut note_ok,
                    &mut eb,
                );
                if st != sift_abi::SiftStatus::Ok {
                    return Err(crate::f2d_storage_ffi::err_from_buf(st, &eb));
                }
            }
            sift_mem_release_os(sift_maint_worker_budget_bytes(1, 1));
            let db = cl.db;
            let is_flush = cl.kind == SIFT_MK_SLAB_FLUSH;
            pg_try_void(move || {
                if standby_skipped {
                    sift_maint_note_tail_deferred(db);
                } else if note_ok {
                    sift_col_meta_note_ok(rel, job, start, is_flush);
                }
            })?;
            let _ = pg_alloc;
            let _ = sift_manifest_read_range;
            Ok(step)
        })
    }
}

#[cfg(feature = "testing")]
/// # Safety
/// `rel` and `claim` must be valid.
pub(crate) unsafe fn sift_f2v_has_sub_l2_parts(
    rel: *mut c_void,
    claim: *mut CSiftMaintClaim,
) -> bool {
    // SAFETY: scans plan cache directory under `VacReadGuard` for sub-L2 parts.
    unsafe {
        run_pg_call_out(rel, false, || {
            let _vac = VacReadGuard::begin(rel)?;
            pg_try(move || {
                let mr = sift_f2v_plan_cache_dir(rel);
                let mut found = false;
                for i in 0..mr.n.max(0) as usize {
                    if found {
                        break;
                    }
                    let e = &*mr.entries.add(i);
                    if (*claim).part_id == 0 || e.part_id == (*claim).part_id {
                        (*claim).part_key = e.key_lo;
                        let mut np: c_int = 0;
                        let parts = sift_manifest_read_parts(rel, e, &mut np);
                        for j in 0..np.max(0) as usize {
                            if (*parts.add(j)).level < super::pg_try::SIFT_MAX_PART_LEVEL {
                                found = true;
                                break;
                            }
                        }
                        pg_free(parts.cast());
                    }
                }
                pg_free(mr.entries.cast());
                found
            })
        })
    }
}

#[cfg(feature = "testing")]
use super::vac_pg_leaves::sift_f2v_plan_cache_dir;

#[inline]
pub(crate) unsafe fn sift_mem_allocset_create(
    parent: *mut HostMemCtx,
    name: *const core::ffi::c_char,
) -> *mut HostMemCtx {
    // SAFETY: forwards opaque PG MemoryContext pointer across `HostMemCtx` alias.
    unsafe {
        crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create(parent.cast(), name).cast()
    }
}
