use crate::f2::storage::abi::base::{
    pg_alloc, pg_free, sift_f2d_mcxt_reset, sift_f2d_mcxt_switch, sift_f2d_top_xact_mcxt,
};
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::runner::part_io::sift_compact_merge_neighbours;
use crate::f2::storage::compact::vac_orch::CW14VacOp;
use crate::f2::storage::compact::vac_req_seal::{
    sift_f2_vac_clear_asked_rel, sift_f2_vac_seal_parts,
};
use crate::f2::storage::compact::vac_run::{CSiftVacRelocInputs, CSiftVacSweepInputs};
use crate::f2::storage::l0::ops::stage::api::sift_stage_flush;
use crate::host::{sift_horizon_vacuum_read_end, sift_mem_release_os, sift_mem_trim_os};
use crate::storage::compact::runner::pg_try::pg_try_void;
use crate::storage::compact::runner::vac::maint_api::{
    sift_f2_maint_queue_rewrites, sift_f2_vac_has_high_cd, sift_f2_vac_request_compact,
};
use crate::storage::compact::runner::vac::par_api::{CSiftMaintWindow, sift_maint_index_window};
use crate::storage::compact::runner::vac::req_plan_api::{
    SiftF2VacPlannedGroupsArgs, sift_f2_maint_request, sift_f2_vac_planned_groups,
};
use crate::storage::compact::runner::vac::run_api::*;
use crate::storage::compact::runner::vac::run_clean::*;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
unsafe fn run_op_inner(v: *mut RunHostCtx, op: c_int, m: *mut CW14VacOp) {
    unsafe {
        let vr = &mut *v;
        let mr = &mut *m;
        match op {
            1 => mr.b0 = sift_fsm_quarantine_backpressure_for(vr.rel, mr.u0),
            2 => mr.b0 = sift_pacer_should_yield(mr.i0 as u32, 0, sift_f2v_now_us()),
            3 => mr.b0 = sift_f2_vac_can_rewrite(mr.u0, mr.i0),
            4 => {
                if mr.b0 {
                    sift_maint_skip_until(mr.i0 as u32, mr.u0);
                } else {
                    sift_maint_skip(mr.i0 as u32);
                }
            }
            5 => sift_maint_stage(SIFT_PHASE_WRITE as u32, mr.i0 as u64, mr.i1 as u64),
            6 => {
                let (mut res, mut eb) = (
                    CSiftCompactResult::default(),
                    sift_abi::SiftErrBuf::default(),
                );
                let _ = crate::f2::storage::root::pg_prims::sift_f2_pg_vac_delay_point_try(&mut eb);
                let g = &*vr.groups.add(mr.i0 as usize);
                mr.b0 = sift_f2_vac_compact_group(SiftF2VacCompactGroupArgs {
                    rel: vr.rel,
                    spec: vr.spec,
                    e: vr.e,
                    gens: g.gens,
                    ngens: g.n,
                    action: mr.i1,
                    keep_level: mr.b0,
                    keep_dead: vr.keep_dead,
                    scoped: vr.scoped,
                    horizon: vr.horizon,
                    cut: vr.cut,
                    cx: vr.cx,
                    res: &mut res,
                    progress: &mut mr.b1,
                });
                mr.u0 = res.bytes_out;
                mr.i0 = res.fail_reason;
            }
            7 => {
                sift_f2_trace_step(1, mr.u0);
                sift_f2d_mcxt_reset(vr.cx);
                release_chunk();
                sift_f2_pace_pay();
            }
            8 => {
                let mut fresh: CSiftPartitionEntry = FromZeros::new_zeroed();
                let prog = mr.b0;
                mr.b0 = false;
                mr.b1 = false;
                if sift_manifest_find_entry(
                    vr.rel,
                    (*vr.e).part_id,
                    (*vr.e).key_lo.as_ptr(),
                    &mut fresh,
                ) {
                    if (prog || (vr.compact != 0 && mr.u0 > 0))
                        && sift_f2_vac_planned_groups(SiftF2VacPlannedGroupsArgs {
                            rel: vr.rel,
                            spec: vr.spec,
                            e: &fresh,
                            horizon: vr.horizon,
                            cut: vr.cut,
                            keep_dead: vr.keep_dead,
                            mode: vr.cmode,
                            compact: vr.compact,
                            settle: ptr::null_mut(),
                            l2_groups: ptr::null_mut(),
                        }) > 0
                    {
                        mr.b0 = true;
                    } else if vr.cmode == SIFT_COMPACT_LIGHT
                        && !vr.l0_only
                        && sift_f2_vac_planned_groups(SiftF2VacPlannedGroupsArgs {
                            rel: vr.rel,
                            spec: vr.spec,
                            e: &fresh,
                            horizon: vr.horizon,
                            cut: vr.cut,
                            keep_dead: vr.keep_dead,
                            mode: SIFT_COMPACT_BACKGROUND,
                            compact: vr.compact,
                            settle: ptr::null_mut(),
                            l2_groups: ptr::null_mut(),
                        }) > 0
                    {
                        mr.b1 = true;
                    }
                }
            }
            9 => {
                let _ = sift_f2_maint_request(
                    vr.rel,
                    SIFT_MK_COMPACT_L2,
                    (*vr.e).part_id,
                    (*vr.e).key_lo.as_ptr(),
                );
            }
            10 => {
                let (mut res, mut eb) = (
                    CSiftCompactResult::default(),
                    sift_abi::SiftErrBuf::default(),
                );
                let _ = crate::f2::storage::root::pg_prims::sift_f2_pg_vac_delay_point_try(&mut eb);
                mr.b0 = sift_f2_vac_compact_group(SiftF2VacCompactGroupArgs {
                    rel: vr.rel,
                    spec: vr.spec,
                    e: vr.e,
                    gens: vr.fold_gens.add(mr.i0 as usize),
                    ngens: 1,
                    action: SIFT_COMPACT_TRY_JOIN,
                    keep_level: true,
                    keep_dead: vr.keep_dead,
                    scoped: vr.scoped,
                    horizon: vr.horizon,
                    cut: vr.cut,
                    cx: vr.cx,
                    res: &mut res,
                    progress: &mut mr.b1,
                });
                mr.u0 = res.bytes_out;
                if mr.b0 {
                    sift_f2_trace_step(1, res.bytes_out);
                    sift_f2d_mcxt_reset(vr.cx);
                }
                sift_f2_pace_pay();
            }
            11 => {
                let gc =
                    sift_col_delta_gc(vr.rel, (*vr.e).part_id, (*vr.e).key_lo.as_ptr(), vr.horizon);
                mr.u0 = gc.bytes_written;
                mr.b0 = gc.gone;
                if gc.bytes_written > 0 {
                    sift_f2_trace_step(1, gc.bytes_written);
                }
            }
            12 => {
                let mut fresh: CSiftPartitionEntry = FromZeros::new_zeroed();
                mr.b0 = sift_manifest_find_entry(
                    vr.rel,
                    (*vr.e).part_id,
                    (*vr.e).key_lo.as_ptr(),
                    &mut fresh,
                ) && sift_f2_vac_has_high_cd(vr.rel, &fresh);
            }
            20 => {
                let mut sd = false;
                let e = vr.mr.entries.add(mr.i0 as usize);
                mr.i0 = sift_f2_vac_planned_groups(SiftF2VacPlannedGroupsArgs {
                    rel: vr.rel,
                    spec: vr.spec,
                    e,
                    horizon: vr.horizon,
                    cut: vr.cut,
                    keep_dead: false,
                    mode: if mr.b0 {
                        SIFT_COMPACT_BACKGROUND
                    } else {
                        SIFT_COMPACT_AUTOVACUUM
                    },
                    compact: 0,
                    settle: if mr.b0 { ptr::null_mut() } else { &mut sd },
                    l2_groups: ptr::null_mut(),
                });
                mr.b0 = sd;
            }
            21 => {
                mr.i0 =
                    sift_l0_slab_due(vr.rel, vr.mr.entries.add(mr.i0 as usize), vr.horizon).state
            }
            22 => mr.b0 = sift_f2_vac_has_high_cd(vr.rel, vr.mr.entries.add(mr.i0 as usize)),
            23 => {
                let e = &*vr.mr.entries.add(mr.i0 as usize);
                mr.b0 =
                    sift_f2_maint_request(vr.rel, SIFT_MK_SLAB_FLUSH, e.part_id, e.key_lo.as_ptr());
            }
            24 => {
                mr.b0 = sift_f2_vac_request_compact(vr.rel, vr.mr.entries.add(mr.i0 as usize), true)
            }
            25 => {
                if !sift_maint_step_spent(sift_f2_step_budget()) {
                    let e = &*vr.mr.entries.add(mr.i0 as usize);
                    let _ = sift_col_delta_gc(vr.rel, e.part_id, e.key_lo.as_ptr(), vr.horizon);
                }
            }
            26 => mr.b0 = sift_f2_maint_queue_rewrites(vr.rel, &vr.mr, vr.backpressure),
            30 => {
                let mut meta: CSiftColMeta = FromZeros::new_zeroed();
                sift_horizon_vacuum_read_begin(vr.rel);
                *vr.vac_read = true;
                sift_stage_flush(vr.rel);
                mr.b0 = clean_maint_fast_path(vr.rel, vr.vmode, mr.b0, vr.cut, &mut meta);
                sift_horizon_vacuum_read_end(vr.rel);
                *vr.vac_read = false;
                if mr.b0 {
                    sift_f2_vac_clear_asked_rel(sift_f2v_rel_id(vr.rel));
                    end_run(v, &meta, false);
                }
            }
            31 => mr.u0 = sift_fsm_reclaim(vr.rel),
            32 => mr.b0 = sift_fsm_quarantine_backpressure(vr.rel),
            33 => {
                sift_horizon_vacuum_read_begin(vr.rel);
                *vr.vac_read = true;
                sift_stage_flush(vr.rel);
                let trimmed = sift_f2_journal_trim(vr.rel);
                sift_f2_trace_phase(vr.tr.cast(), c"settle".as_ptr());
                if mr.b0 {
                    let _ = sift_f2_settled_manifest(vr.rel, vr.spec);
                } else {
                    settle_due(vr.rel, vr.spec, vr.horizon, mr.b1);
                }
                sift_horizon_vacuum_read_end(vr.rel);
                *vr.vac_read = false;
                mr.b0 = trimmed;
            }
            34 => {
                let mut sver = 0u64;
                sift_horizon_vacuum_read_begin(vr.rel);
                *vr.vac_read = true;
                sift_f2_trace_phase(vr.tr.cast(), c"seal".as_ptr());
                sift_f2_vac_seal_parts(vr.rel, vr.horizon, ptr::null(), &mut sver);
                if sift_f2v_rel_indisvalid(vr.rel) && sift_col_track_on(vr.rel) {
                    let _ = sift_f2_track_seal_step(vr.rel, false, !sift_f2v_is_autovac(), 0);
                }
                sift_f2_tier_maintain(vr.rel, sift_f2_store_open(vr.rel), vr.horizon, false);
                vr.mr = sift_manifest_read_range(vr.rel, ptr::null(), ptr::null());
                mr.b0 =
                    mr.b0 || !hand_off_entries(vr.rel, vr.spec, &vr.mr, vr.horizon, vr.cut, mr.b1);
                sift_horizon_vacuum_read_end(vr.rel);
                *vr.vac_read = false;
                mr.u0 = sver;
                mr.i0 = vr.mr.n;
            }
            37 => mr.b0 = sift_maint_step_spent(sift_f2_step_budget()),
            40 => {
                let (mut pw, mut ip, mut lb, mut vw, mut pws, mut mws) =
                    (false, false, false, 0, 0, 0);
                sift_f2v_sweep_env(
                    vr.rel, &mut pw, &mut ip, &mut lb, &mut vw, &mut pws, &mut mws,
                );
                *mr.p0.cast::<CSiftVacSweepInputs>() = CSiftVacSweepInputs {
                    preagg: (*vr.spec).preagg,
                    list_lookup: !sift_list_lookup_option(vr.rel).is_null(),
                    snapshot_blocked: sift_vacuum_snapshot_blocked(),
                    autovac: sift_f2v_is_autovac(),
                    par_worker: pw,
                    cleanup: vr.vmode == SIFT_F2_VACUUM_CLEANUP,
                    in_parallel: ip,
                    local_buffers: lb,
                    hold: vr.vac_hold,
                    vacuum_workers: vw,
                    parallel_workers: pws,
                    maintenance_workers: mws,
                    nentries: vr.mr.n,
                };
            }
            41 => {
                let old = sift_f2d_mcxt_switch(sift_f2d_top_xact_mcxt());
                let sz = size_of::<OwedCompactHdr>()
                    + (vr.mr.n.max(0) as usize) * size_of::<CSiftPartitionEntry>();
                let buf = pg_alloc(ptr::null_mut(), sz, false);
                (*buf.cast::<OwedCompactHdr>()).n = vr.mr.n;
                if vr.mr.n > 0 {
                    ptr::copy_nonoverlapping(
                        vr.mr.entries.cast::<u8>(),
                        buf.add(size_of::<OwedCompactHdr>()),
                        (vr.mr.n as usize) * size_of::<CSiftPartitionEntry>(),
                    );
                }
                sift_f2d_mcxt_switch(old);
                if !sift_vacuum_owes(vr.info, owed_lookup_compact, buf.cast()) {
                    pg_free(buf);
                }
            }
            42 => {
                mr.i0 = sift_f2_vac_planned_groups(SiftF2VacPlannedGroupsArgs {
                    rel: vr.rel,
                    spec: vr.spec,
                    e: vr.mr.entries.add(mr.i0 as usize),
                    horizon: vr.horizon,
                    cut: vr.cut,
                    keep_dead: mr.b0,
                    mode: mr.i1,
                    compact: 0,
                    settle: ptr::null_mut(),
                    l2_groups: ptr::null_mut(),
                });
            }
            43 => sift_f2_trace_phase_total(vr.tr, c"compact".as_ptr(), mr.u0),
            44 => {
                if vr.window.is_null() {
                    vr.window =
                        pg_alloc(ptr::null_mut(), size_of::<CSiftMaintWindow>(), true).cast();
                    (*vr.window).horizon = vr.horizon;
                    (*vr.window).cut = vr.cut;
                    (*vr.window).backpressure = mr.b0;
                }
                let idx = mr.i0 as usize;
                mr.b0 = sift_maint_index_window(
                    vr.rel,
                    vr.window,
                    vr.mr.entries.add(idx),
                    vr.mr.n - mr.i0,
                );
                mr.i0 = (*vr.window).n;
            }
            45 => {
                let idx = mr.i0 as usize;
                mr.u0 = (*vr.window).written[idx];
                mr.i0 = (*vr.window).steps[idx];
            }
            46 => {
                let idx = mr.i0 as usize;
                let cd_ptr = if mr.b1 {
                    &raw mut mr.u1
                } else {
                    ptr::null_mut()
                };
                mr.i0 = sift_compact_foreground(SiftCompactForegroundArgs {
                    rel: vr.rel,
                    spec: vr.spec,
                    initial: vr.mr.entries.add(idx),
                    horizon: vr.horizon,
                    cut: vr.cut,
                    cx: vr.cx,
                    budget: vr.budget,
                    written: &mut mr.u0,
                    all: vr.vmode == SIFT_F2_VACUUM_MERGE_ALL,
                    l0_only: mr.b0,
                    cd_written: cd_ptr,
                });
            }
            47 => mr.b0 = delta_work_remains(vr.rel, vr.spec, vr.mr.entries.add(mr.i0 as usize)),
            48 => {
                if !vr.window.is_null() {
                    pg_free(vr.window);
                    vr.window = ptr::null_mut();
                }
                sift_f2v_finish_sweep_u64set(
                    sift_f2v_rel_id(vr.rel),
                    vr.mr.entries,
                    mr.cp0.cast(),
                    mr.i0,
                );
                sift_mem_trim_os();
                sift_mem_release_os(sift_maint_worker_budget_bytes(1, 1));
            }
            50 => {
                let _ = sift_compact_merge_neighbours(vr.rel);
            }
            51 => sift_vacuum_say_deferred((*vr.info).message_level, mr.u0),
            52 => sift_f2_pace_pay(),
            53 => {
                let (mut pw, mut ip, mut lb, mut vw, mut pws, mut mws) =
                    (false, false, false, 0, 0, 0);
                sift_f2v_sweep_env(
                    vr.rel, &mut pw, &mut ip, &mut lb, &mut vw, &mut pws, &mut mws,
                );
                mr.b0 = !sift_xid_unassignable() && !ip;
                mr.b1 = mr.b0 && sift_f2_scoped(vr.rel);
            }
            54 => {
                sift_f2_trace_phase(vr.tr.cast(), c"scope".as_ptr());
                mr.i0 = if mr.b0 {
                    sift_f2_scope_refresh_merged(vr.rel)
                } else {
                    sift_f2_scope_refresh(vr.rel)
                };
            }
            55 => defer_scopes(vr.rel, mr.b0),
            56 => mr.i0 = sift_compact_pack_tails(vr.rel),
            60 => {
                let mut meta: CSiftColMeta = FromZeros::new_zeroed();
                sift_f2v_meta_read(vr.rel, &mut meta);
                *mr.p0.cast::<CSiftVacRelocInputs>() = CSiftVacRelocInputs {
                    reusable: sift_fsm_reusable_blocks(vr.rel),
                    dead_before: vr.meta_before.total_dead,
                    total_l0: meta.total_l0,
                    tuples_removed: (*vr.stats).tuples_removed,
                    high_water: meta.high_water,
                    has_l0_count: (meta.state_flags & SIFT_META_FLAG_L0_COUNT) != 0,
                };
            }
            61 => {
                let mut lock_skipped = false;
                let _ = sift_f2_tail_relocate_ex(SiftF2TailRelocateExArgs {
                    rel: vr.rel,
                    store: sift_f2_store_open(vr.rel),
                    horizon: vr.horizon,
                    _hot_cut: vr.cut.at,
                    skip_scope: mr.b0,
                    keep_dead: false,
                    skip_gen_from: if mr.b1 { vr.pass_gen_floor } else { 0 },
                    lock_skipped: &mut lock_skipped,
                });
                mr.b0 = lock_skipped;
            }
            62 => {
                mr.b0 = sift_f2_tail_rehome_settled(vr.rel)
                    && sift_fsm_reusable_blocks(vr.rel) >= 2 * SIFT_FSM_SLAB_FIRST as u64
                    && sift_manifest_pack_due(vr.rel);
            }
            63 => sift_fsm_meta_pool_drain(vr.rel),
            70 => mr.b0 = sift_vacuum_owes(vr.info, owed_tail, ptr::null()),
            71 => {
                sift_f2_trace_phase(vr.tr.cast(), c"shrink".as_ptr());
                let shrink = sift_fsm_tail_shrink(vr.rel, false);
                mr.b0 = shrink.lock_skipped;
                mr.b1 = shrink.standby_skipped;
            }
            72 => sift_fsm_reclaim_maintenance(vr.rel),
            73 => sift_f2_vac_clear_asked_rel(sift_f2v_rel_id(vr.rel)),
            74 => {
                let _ = sift_col_open_meta(vr.rel, &mut vr.meta_after);
                let b1 = core::slice::from_raw_parts(
                    (&raw const vr.meta_after).cast::<u8>(),
                    size_of::<CSiftColMeta>(),
                );
                let b2 = core::slice::from_raw_parts(
                    (&raw const vr.meta_before).cast::<u8>(),
                    size_of::<CSiftColMeta>(),
                );
                if sift_f2v_rel_indisvalid(vr.rel) && (mr.b0 || b1 != b2) {
                    sift_col_meta_note_ok(vr.rel, SIFT_JOB_VACUUM, vr.start, false);
                    let _ = sift_col_open_meta(vr.rel, &mut vr.meta_after);
                }
            }
            75 => {
                let (mut pw, mut ip, mut lb, mut vw, mut pws, mut mws) =
                    (false, false, false, 0, 0, 0);
                sift_f2v_sweep_env(
                    vr.rel, &mut pw, &mut ip, &mut lb, &mut vw, &mut pws, &mut mws,
                );
                mr.b0 = !sift_f2v_is_autovac()
                    && sift_f2v_rel_indisvalid(vr.rel)
                    && !sift_xid_unassignable()
                    && !ip
                    && !sift_maint_standby_blocks_tail();
            }
            76 => clean_maint_record(vr.rel, &vr.meta_after, &vr.mr, mr.u0, vr.cut),
            77 => {
                pg_free(vr.mr.entries);
                end_run(v, &vr.meta_after, mr.b0);
            }
            _ => {}
        }
    }
}
pub(crate) unsafe fn vac_run_op_try(
    ctx: *mut c_void,
    op: c_int,
    m: *mut CW14VacOp,
) -> Result<(), SiftError> {
    unsafe { pg_try_void(move || run_op_inner(ctx.cast(), op, m)) }
}
