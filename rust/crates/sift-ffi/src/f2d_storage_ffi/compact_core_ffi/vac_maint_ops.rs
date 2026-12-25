//! `vac_maint_op_try` dispatcher split from `vac_maint_api.rs`.
#![allow(unused_imports)]

//! Direct C-ABI entrypoints & `vac_maint_op_try` dispatcher replacing `src/col/f2/vacuum/maint.c` (808 C LOC).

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

use super::pg_try::{CSiftCompactPolicy, pg_try, pg_try_void, run_pg_call, run_pg_call_out};
use super::vac_req_plan_api::{
    sift_f2_maint_request, sift_f2_maint_request_settle, sift_f2_maint_request_tier,
    sift_f2_vac_planned_groups, sift_f2_vac_request_parts,
};
use super::vac_run_api::{
    CSiftColMeta, CSiftFsmStats, CSiftSlabDue, sift_f2_fold_due_raw, sift_f2_vac_compact_partition,
    sift_f2_vac_fold_high_cd, sift_f2_vac_shrink_tail,
};

use super::vac_maint_api::*;

unsafe fn maint_op_inner(c: *mut MaintHostCtx, op: c_int, m: *mut CW14VacOp) {
    // SAFETY: dispatches one maintenance step primitive inside `pg_try`.
    unsafe {
        let cr = &mut *c;
        let mr = &mut *m;
        let e = mr.cp0.cast::<CSiftPartitionEntry>();
        match op {
            1 => {
                let rd = if mr.b0 {
                    sift_manifest_read_leaf_from(cr.rel, mr.cp0.cast())
                } else {
                    sift_f2v_maint_read_claim(cr.rel, cr.claim)
                };
                mr.p0 = rd.entries.cast();
                mr.i0 = rd.n;
            }
            2 => {
                if !mr.p0.is_null() {
                    pg_free(mr.p0);
                }
            }
            3 => {
                mr.b0 = sift_manifest_find_entry(cr.rel, mr.u0, mr.cp0.cast(), mr.p0.cast());
            }
            4 => match mr.i0 {
                0 => {
                    let min_l0 = if sift_derived_base_has_derived(cr.rel) {
                        1u16
                    } else {
                        2u16
                    };
                    mr.b0 = (*e).l0_count >= min_l0
                        && sift_l0_slab_due(cr.rel, e, cr.horizon).state == SIFT_SLAB_ABSENT;
                }
                1 => mr.u32_0 = sift_f2_fold_pages(cr.rel, e),
                2 => mr.b0 = partition_dead_due(cr.rel, e),
                3 => mr.b0 = single_dead_l0(cr.rel, e),
                4 => mr.b0 = sift_f2_l0_crowded(cr.rel),
                5 => mr.b0 = sift_pacer_defer(SIFT_TIER_P2 as u32, sift_f2v_rel_id(cr.rel)),
                _ => {
                    let sl = sift_l0_slab_due(cr.rel, e, cr.horizon);
                    mr.i0 = sl.state;
                    mr.u32_0 = sl.head;
                    mr.u0 = sl.wait_xid;
                }
            },
            5 => sift_maint_stage(mr.i0 as u32, mr.i1 as u64, u64::from(mr.u32_0)),
            6 => {
                if mr.b0 {
                    sift_maint_skip_until(mr.i0 as u32, mr.u0);
                } else {
                    sift_maint_skip(mr.i0 as u32);
                }
            }
            7 => {
                sift_f2d_mcxt_switch(cr.plan);
                if mr.b0 {
                    let mut cd_w = 0u64;
                    mr.i0 = sift_f2_vac_fold_high_cd(
                        cr.rel,
                        &(*cr.store).spec,
                        e,
                        cr.horizon,
                        cr.cut,
                        cr.cx,
                        &mut cd_w,
                        cr.keep_dead,
                        &mut mr.b1,
                    );
                    mr.u1 = cd_w;
                } else {
                    #[cfg(feature = "testing")]
                    let settle = (*cr.claim).kind == SIFT_MK_L0_SETTLE;
                    #[cfg(feature = "testing")]
                    let (mut l0_before, mut wal_before, mut fpi_before, out_before) =
                        (0u64, 0u64, 0i64, mr.u0);
                    #[cfg(feature = "testing")]
                    if settle {
                        sift_f2v_settle_log_before(
                            cr.rel,
                            e,
                            &mut l0_before,
                            &mut wal_before,
                            &mut fpi_before,
                        );
                    }
                    mr.i0 = sift_f2_vac_compact_partition(
                        cr.rel,
                        &(*cr.store).spec,
                        e,
                        cr.horizon,
                        cr.cut,
                        cr.cx,
                        sift_f2_step_budget(),
                        &mut mr.u0,
                        cr.claim,
                        false,
                        cr.backpressure,
                        cr.keep_dead,
                        mr.u8_0,
                        &mut mr.b1,
                    );
                    #[cfg(feature = "testing")]
                    if settle {
                        sift_f2v_settle_log_after(
                            cr.rel, e, l0_before, out_before, mr.u0, wal_before, fpi_before,
                        );
                    }
                }
                sift_f2d_mcxt_switch(cr.caller);
                sift_f2d_mcxt_reset(cr.plan);
            }
            8 => {
                mr.b0 = sift_f2_maint_request_tier(
                    cr.rel,
                    mr.i0,
                    mr.i1,
                    (*e).part_id,
                    (*e).key_lo.as_ptr(),
                );
            }
            9 => {
                mr.b0 = sift_l0_slab_flush_at(
                    cr.rel,
                    (*e).part_id,
                    (*e).key_lo.as_ptr(),
                    (&raw const (*cr.store).spec).cast(),
                    mr.u32_0,
                );
            }
            10 => mr.b0 = sift_pend_del_worker_ready(cr.rel, e, mr.b0),
            11 => {
                let _ = sift_del_bulk(
                    cr.rel,
                    (*e).part_id,
                    (*e).key_lo.as_ptr(),
                    ptr::null(),
                    0,
                    true,
                    &(*cr.store).spec,
                );
            }
            12 => mr.b0 = sift_maint_step_spent(mr.u0),
            13 => mr.u0 = sift_maint_step_bytes(),
            14 => {
                mr.b0 = sift_maint_step_active()
                    && sift_maint_step_bytes() + sift_maint_page_write_cost(cr.rel, 1) > mr.u0;
            }
            15 => {
                if mr.b0 {
                    let mut eb = sift_abi::SiftErrBuf::default();
                    let _ =
                        crate::f2d_storage_ffi::pg_prims::sift_f2_pg_vac_delay_point_try(&mut eb);
                }
                sift_f2_pace_pay();
            }
            16 => {
                cr.backpressure = sift_fsm_quarantine_backpressure(cr.rel);
                mr.b0 = cr.backpressure;
            }
            17 => sift_fsm_reclaim_maintenance(cr.rel),
            18 => {
                let rel = cr.rel;
                let claim = cr.claim;
                run_pg_call(rel, || {
                    let _vac = VacReadGuard::begin(rel)?;
                    pg_try_void(move || {
                        let rd = sift_f2v_maint_read_claim(rel, claim);
                        sift_f2_maint_note_parts(rel, rd.entries, rd.n, true);
                        pg_free(rd.entries.cast());
                    })
                });
            }
            19 => {
                if sift_maint_here_available() {
                    let _ = sift_f2_request_tail_if_due(cr.rel);
                }
            }
            20 => {
                let _ = sift_compact_merge_neighbours(cr.rel);
            }
            21 => {
                let _ = sift_compact_pack_tails(cr.rel);
            }
            22 => mr.i0 = sift_f2_scope_refresh(cr.rel),
            23 => mr.b0 = (sift_f2v_meta_compat_flags(cr.rel) & SIFT_COMPAT_PACK_OWNERS) != 0,
            24 => mr.b0 = sift_maint_standby_blocks_tail(),
            25 => {
                let cur = mr.p0.cast::<CSiftMaintCursor>();
                let sh = sift_f2_vac_shrink_tail(cr.rel, cr.horizon, cr.cut.at, cur);
                mr.b0 = sh.standby_skipped;
                mr.b1 = sh.lock_skipped;
                mr.b2 = if sh.standby_skipped {
                    false
                } else {
                    let more = (*cur).active || (*cur).rewind;
                    if !(*cur).active {
                        (*cur).rewind = false;
                    }
                    more
                };
            }
            26 => sift_pacer_note_lock_yield(sift_f2v_rel_id(cr.rel)),
            27 => sift_maint_set_cursor(cr.claim.cast(), mr.cp0.cast()),
            28 => mr.i0 = sift_f2_track_seal_step(cr.rel, true, mr.b0, mr.i64_0),
            29 => {
                let mut fresh: CSiftPartitionEntry = zeroed();
                sift_f2_vac_seal_parts(cr.rel, cr.horizon, e, ptr::null_mut());
                mr.b0 = !mr.b0
                    && sift_manifest_find_entry(
                        cr.rel,
                        (*e).part_id,
                        (*e).key_lo.as_ptr(),
                        &mut fresh,
                    )
                    && sift_compact_merge_due(cr.rel, (&raw const fresh).cast());
                sift_f2s_bridge_prune(cr.rel);
            }
            30 => {
                if mr.b0 {
                    let _ = sift_f2_maint_request(cr.rel, SIFT_MK_MERGE_PART, 0, ptr::null());
                }
                if sift_f2_scoped(cr.rel) {
                    let _ = sift_f2_scope_request_refresh(cr.rel);
                }
                if !mr.b1 {
                    let _ = sift_f2_request_tail_if_due(cr.rel);
                }
            }
            31 => {
                mr.b0 = false;
                if sift_fsm_stats_fast(cr.rel).struct_pending_blocks > 0 {
                    sift_fsm_reclaim_maintenance(cr.rel);
                    let pk = sift_fsm_quarantine_peek(cr.rel);
                    mr.b0 = pk.struct_pending_blocks > 0
                        && !pk.struct_reader_blocked
                        && !pk.struct_replay_blocked;
                }
            }
            32 => {
                if mr.b0 {
                    sift_horizon_vacuum_read_begin(cr.rel);
                    cr.vac_read_active = true;
                } else if cr.vac_read_active {
                    cr.vac_read_active = false;
                    sift_horizon_vacuum_read_end(cr.rel);
                }
            }
            40 => {
                let fe = &*cr.flush_entries.add(mr.i0 as usize);
                sift_f2_maint_request_settle(cr.rel, fe.part_id, fe.key_lo.as_ptr());
            }
            41 => {
                let fe = cr.flush_entries.add(mr.i0 as usize);
                mr.b0 =
                    sift_compact_light_maybe(fe.cast(), (&raw const cr.cut).cast(), cr.keep_dead);
            }
            42 => {
                let mut k = SIFT_MK_COMPACT_PART;
                if cr.horizon == 0 {
                    cr.horizon = sift_standby_safe_horizon(cr.rel, false);
                }
                let fe = cr.flush_entries.add(mr.i0 as usize);
                mr.b0 = partition_compact_due(
                    cr.rel,
                    cr.store,
                    fe,
                    cr.horizon,
                    cr.cut,
                    cr.keep_dead,
                    &mut k,
                );
                mr.i0 = k;
                mr.u0 = cr.horizon;
            }
            43 => {
                let fe = &*cr.flush_entries.add(mr.i0 as usize);
                if mr.b0 {
                    let _ = sift_f2_vac_request_parts(
                        cr.rel,
                        mr.i1,
                        mr.i64_0 as c_int,
                        mr.u32_0,
                        fe.part_id,
                        fe.key_lo.as_ptr(),
                        true,
                        mr.u0,
                    );
                } else {
                    let _ = sift_f2_maint_request(cr.rel, mr.i1, fe.part_id, fe.key_lo.as_ptr());
                }
            }
            _ => {}
        }
    }
}

/// Replaces `sift_w14_maint_op` directly in Rust.
///
/// # Safety
/// `ctx` points to a live `MaintHostCtx`; `m` is writable.
pub(crate) unsafe fn vac_maint_op_try(
    ctx: *mut c_void,
    op: c_int,
    m: *mut CW14VacOp,
) -> Result<(), SiftError> {
    // SAFETY: dispatches `maint_op_inner` inside `pg_try`.
    unsafe { pg_try_void(move || maint_op_inner(ctx.cast(), op, m)) }
}
