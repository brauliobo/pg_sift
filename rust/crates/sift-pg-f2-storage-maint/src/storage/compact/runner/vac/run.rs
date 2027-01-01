use crate::f2::storage::abi::base::{pg_alloc, pg_free, sift_f2d_mcxt_reset, sift_f2d_top_xact_mcxt};
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::runner::part_io::sift_compact_merge_neighbours;
use crate::f2::storage::compact::vac_orch::entry_to_info;
use crate::f2::storage::compact::vac_req_seal::{sift_f2_vac_clear_asked_rel, sift_f2_vac_seal_parts};
use crate::f2::storage::l0::ops::stage::api::sift_stage_flush;
use crate::f2::storage::root::pg_prims::vac_delay_point;
use crate::storage::compact::runner::pg_try::{pg_try, pg_try_void};
use crate::storage::compact::runner::vac::maint_api::{
    sift_f2_maint_queue_rewrites, sift_f2_vac_has_high_cd, sift_f2_vac_request_compact,
};
use crate::storage::compact::runner::vac::par_api::{CSiftMaintWindow, sift_maint_index_window};
use crate::storage::compact::runner::vac::req_plan_api::{sift_f2_maint_request, sift_f2_vac_planned_groups};
use crate::storage::compact::runner::vac::run_api::*;
use crate::storage::compact::runner::vac::run_clean::*;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_f2_compact::vac::orch::{
    VacCompactPartCtx, VacCompactPartHost, VacGroupSummary, VacPartInfo, run_vac_compact_partition,
};
use sift_f2_compact::vac::run_exec::{VacRunMainHost, run_fold_high_cd, run_hand_off, run_vacuum_step_body};
use sift_f2_compact::vac::sweep::{SweepInputs, VacSweepHost};
use sift_f2_compact::vac::tail::{RelocInputs, VacTailHost};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::GetCurrentTimestamp;

struct PgVcpHost<'a, 'r>(&'a mut RunHostCtx<'r>);

impl VacCompactPartHost for PgVcpHost<'_, '_> {
    fn quarantine_bp_for(&mut self, blocks: u64) -> Result<bool, SiftError> {
        let rel = self.0.rel;
        sift_pg_f2_storage::manifest::fsm::rt_release::under_backpressure(&*rel, blocks)
    }

    fn pacer_should_yield(&mut self, tier: i32) -> Result<bool, SiftError> {
        pg_try(move || (crate::host::bindings().maint.sift_pacer_should_yield)(tier as u32, 0, GetCurrentTimestamp()))
    }

    fn can_rewrite(&mut self, output_bytes: u64, nparts: i32) -> Result<bool, SiftError> {
        unsafe { pg_try(move || sift_f2_vac_can_rewrite(output_bytes, nparts)) }
    }

    fn maint_skip(&mut self, reason: i32) {
        let _ = pg_try_void(move || (crate::host::bindings().maint.sift_maint_skip)(reason as u32));
    }

    fn maint_skip_until(&mut self, reason: i32, xid: u64) {
        let _ = pg_try_void(move || (crate::host::bindings().maint.sift_maint_skip_until)(reason as u32, xid));
    }

    fn maint_stage_write(&mut self, idx: i32, total: i32) {
        let _ = pg_try_void(move || {
            (crate::host::bindings().maint.sift_maint_stage)(SIFT_PHASE_WRITE as u32, idx as u64, total as u64)
        });
    }

    fn compact_group(
        &mut self,
        group_idx: usize,
        action: i32,
        keep_level: bool,
        progress: &mut bool,
    ) -> Result<(bool, u64, i32), SiftError> {
        vac_delay_point()?;
        let vr = &*self.0;
        let (rel, spec, e, groups, keep_dead, scoped, horizon, cut, cx) =
            (vr.rel, vr.spec, vr.e, vr.groups, vr.keep_dead, vr.scoped, vr.horizon, vr.cut, vr.cx);
        let mut prog = *progress;
        let (ok, bytes_out, fail_reason, prog_out) = unsafe {
            pg_try(move || {
                let mut res = CSiftCompactResult::default();
                let g = &*groups.add(group_idx);
                let ok = sift_f2_vac_compact_group(SiftF2VacCompactGroupArgs {
                    rel: rel.as_ptr(),
                    spec,
                    e,
                    gens: g.gens,
                    ngens: g.n,
                    action,
                    keep_level,
                    keep_dead,
                    scoped,
                    horizon,
                    cut,
                    cx,
                    res: &mut res,
                    progress: &mut prog,
                });
                (ok, res.bytes_out, res.fail_reason, prog)
            })?
        };
        *progress = prog_out;
        Ok((ok, bytes_out, fail_reason))
    }

    fn post_group_cleanup(&mut self, bytes_out: u64) {
        let cx = self.0.cx;
        let _ = unsafe {
            pg_try_void(move || {
                sift_f2_trace_step(1, bytes_out);
                sift_f2d_mcxt_reset(cx);
                release_chunk();
                (crate::host::bindings().maint.sift_f2_pace_pay)();
            })
        };
    }

    fn check_post_more_and_l2(&mut self, progress: bool, written: u64) -> Result<(bool, bool), SiftError> {
        let vr = &*self.0;
        let (rel, spec, e, horizon, cut, keep_dead, cmode, compact, l0_only) =
            (vr.rel, vr.spec, vr.e, vr.horizon, vr.cut, vr.keep_dead, vr.cmode, vr.compact, vr.l0_only);
        unsafe {
            pg_try(move || {
                let mut fresh: CSiftPartitionEntry = FromZeros::new_zeroed();
                let er = &*e;
                if !sift_manifest_find_entry(rel, er.part_id, er.key_lo.as_ptr(), (&raw mut fresh).cast()) {
                    return (false, false);
                }
                if (progress || (compact != 0 && written > 0))
                    && sift_f2_vac_planned_groups(
                        rel,
                        spec,
                        &fresh,
                        horizon,
                        cut,
                        keep_dead,
                        cmode,
                        compact,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ) > 0
                {
                    (true, false)
                } else if cmode == SIFT_COMPACT_LIGHT
                    && !l0_only
                    && sift_f2_vac_planned_groups(
                        rel,
                        spec,
                        &fresh,
                        horizon,
                        cut,
                        keep_dead,
                        SIFT_COMPACT_BACKGROUND,
                        compact,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ) > 0
                {
                    (false, true)
                } else {
                    (false, false)
                }
            })
        }
    }

    fn request_l2(&mut self) -> Result<(), SiftError> {
        let (rel, e) = (self.0.rel, self.0.e);
        unsafe {
            pg_try_void(move || {
                let er = &*e;
                let _ = sift_f2_maint_request(rel.as_ptr(), SIFT_MK_COMPACT_L2, er.part_id, er.key_lo.as_ptr());
            })
        }
    }
}

struct PgVacMainHost<'a, 'r>(&'a mut RunHostCtx<'r>);

impl VacRunMainHost for PgVacMainHost<'_, '_> {
    fn fast_path_clean(&mut self, changed: bool) -> Result<bool, SiftError> {
        let v: *mut RunHostCtx<'_> = self.0;
        unsafe {
            pg_try(move || {
                let vr = &mut *v;
                let mut meta: CSiftColMeta = FromZeros::new_zeroed();
                (crate::host::bindings().crt.sift_horizon_vacuum_read_begin)(vr.rel.as_ptr());
                *vr.vac_read = true;
                sift_stage_flush(vr.rel.as_ptr());
                let ok = clean_maint_fast_path(vr.rel.as_ptr(), vr.vmode, changed, vr.cut, &mut meta);
                (crate::host::bindings().crt.sift_horizon_vacuum_read_end)(vr.rel.as_ptr());
                *vr.vac_read = false;
                if ok {
                    sift_f2_vac_clear_asked_rel(vr.rel.oid());
                    end_run(v, &meta, false);
                }
                ok
            })
        }
    }

    fn settle_phase(&mut self, full: bool, settle_bp: bool) -> Result<bool, SiftError> {
        let v: *mut RunHostCtx<'_> = self.0;
        unsafe {
            pg_try(move || {
                let vr = &mut *v;
                (crate::host::bindings().crt.sift_horizon_vacuum_read_begin)(vr.rel.as_ptr());
                *vr.vac_read = true;
                sift_stage_flush(vr.rel.as_ptr());
                let trimmed = sift_f2_journal_trim(vr.rel);
                sift_f2_trace_phase(vr.tr.cast(), c"settle".as_ptr());
                if full {
                    let _ = sift_f2_settled_manifest(vr.rel, &*vr.spec);
                } else {
                    settle_due(vr.rel.as_ptr(), vr.spec, vr.horizon, settle_bp);
                }
                (crate::host::bindings().crt.sift_horizon_vacuum_read_end)(vr.rel.as_ptr());
                *vr.vac_read = false;
                trimmed
            })
        }
    }

    fn seal_tier_and_handoff(&mut self, full: bool, backpressure: bool) -> Result<(u64, i32, bool), SiftError> {
        let v: *mut RunHostCtx<'_> = self.0;
        unsafe {
            pg_try(move || {
                let vr = &mut *v;
                let mut sver = 0u64;
                (crate::host::bindings().crt.sift_horizon_vacuum_read_begin)(vr.rel.as_ptr());
                *vr.vac_read = true;
                sift_f2_trace_phase(vr.tr.cast(), c"seal".as_ptr());
                sift_f2_vac_seal_parts(vr.rel, vr.horizon, ptr::null(), &mut sver);
                if sift_f2v_rel_indisvalid(vr.rel) && (crate::host::bindings().f1.sift_col_track_on)(vr.rel.as_ptr()) {
                    let _ = sift_f2_track_seal_step(vr.rel, false, !sift_f2v_is_autovac(), 0);
                }
                sift_f2_tier_maintain(
                    vr.rel.as_ptr(),
                    sift_f2_store_open(vr.rel.as_ptr()),
                    vr.horizon,
                    sift_f2v_keeps_dead(vr.rel),
                );
                vr.mr = sift_manifest_read_range(vr.rel.as_ptr(), ptr::null(), ptr::null());
                let run_sweep =
                    full || !hand_off_entries(vr.rel.as_ptr(), vr.spec, &vr.mr, vr.horizon, vr.cut, backpressure);
                (crate::host::bindings().crt.sift_horizon_vacuum_read_end)(vr.rel.as_ptr());
                *vr.vac_read = false;
                (sver, vr.mr.n, run_sweep)
            })
        }
    }
}

fn mr_entries(mr: &crate::f2::storage::abi::structs::CSiftManifestRead) -> &[CSiftPartitionEntry] {
    unsafe { opt_slice(mr.entries, mr.n.max(0) as usize) }
}
impl VacSweepHost for PgVacMainHost<'_, '_> {
    fn sweep_inputs(&mut self) -> Result<SweepInputs, SiftError> {
        let v: *mut RunHostCtx<'_> = self.0;
        unsafe {
            pg_try(move || {
                let vr = &*v;
                let (mut pw, mut ip, mut lb, mut vw, mut pws, mut mws) = (false, false, false, 0, 0, 0);
                sift_f2v_sweep_env(vr.rel.as_ptr(), &mut pw, &mut ip, &mut lb, &mut vw, &mut pws, &mut mws);
                SweepInputs {
                    has_preagg: (&*vr.spec).preagg,
                    has_list_lookup: !(crate::host::bindings().preagg.sift_list_lookup_option)(vr.rel.as_ptr())
                        .is_null(),
                    snapshot_blocked: (crate::host::bindings().maint.sift_vacuum_snapshot_blocked)(),
                    is_autovac: sift_f2v_is_autovac(),
                    is_par_worker: pw,
                    mode_is_cleanup: vr.vmode == SIFT_F2_VACUUM_CLEANUP,
                    in_par_mode: ip,
                    uses_local_bufs: lb,
                    vac_hold: vr.vac_hold,
                    vac_par_workers: vw,
                    max_par_workers: pws,
                    max_par_maint_workers: mws,
                    nentries: vr.mr.n,
                }
            })
        }
    }

    fn owe_compactions(&mut self) -> Result<(), SiftError> {
        let v: *mut RunHostCtx<'_> = self.0;
        unsafe {
            pg_try_void(move || {
                let vr = &*v;
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sift_f2d_top_xact_mcxt());
                let sz = size_of::<OwedCompactHdr>() + (vr.mr.n.max(0) as usize) * size_of::<CSiftPartitionEntry>();
                let buf = pg_alloc(None, sz, false);
                (&mut *buf.cast::<OwedCompactHdr>()).n = vr.mr.n;
                if vr.mr.n > 0 {
                    sift_pg_base::guard::copy_opt(
                        vr.mr.entries.cast::<u8>(),
                        buf.byte_add(size_of::<OwedCompactHdr>()),
                        (vr.mr.n.max(0) as usize) * size_of::<CSiftPartitionEntry>(),
                    );
                }
                drop(_mcxt);
                if !(crate::host::bindings().maint.sift_vacuum_owes)(vr.info, owed_lookup_compact, buf.cast()) {
                    pg_free(buf);
                }
            })
        }
    }

    fn planned_groups(&mut self, entry: usize, backpressure: bool, mode: i32) -> Result<i32, SiftError> {
        let v: *mut RunHostCtx<'_> = self.0;
        unsafe {
            pg_try(move || {
                let vr = &*v;
                let entries = mr_entries(&vr.mr);
                sift_f2_vac_planned_groups(
                    vr.rel,
                    vr.spec,
                    &entries[entry],
                    vr.horizon,
                    vr.cut,
                    backpressure,
                    mode,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            })
        }
    }

    fn trace_compactions(&mut self, planned: u64) -> Result<(), SiftError> {
        let tr = self.0.tr;
        unsafe { pg_try_void(move || sift_f2_trace_phase_total(tr, c"compact", planned)) }
    }

    fn open_window(&mut self, first: usize, backpressure: bool) -> Result<(bool, usize), SiftError> {
        let v: *mut RunHostCtx<'_> = self.0;
        unsafe {
            pg_try(move || {
                let vr = &mut *v;
                if vr.window.is_null() {
                    vr.window = pg_alloc(None, size_of::<CSiftMaintWindow>(), true).cast();
                    let w = &mut *vr.window;
                    w.horizon = vr.horizon;
                    w.cut = vr.cut;
                    w.backpressure = backpressure;
                    w.merge_all = vr.vmode == SIFT_F2_VACUUM_MERGE_ALL;
                }
                let entries = mr_entries(&vr.mr);
                let ok = sift_maint_index_window(vr.rel.as_ptr(), vr.window, &entries[first], vr.mr.n - first as i32);
                (ok, (&*vr.window).n.max(1) as usize)
            })
        }
    }

    fn window_step(&mut self, slot: usize) -> Result<(i32, u64), SiftError> {
        let w = self.0.window;
        unsafe {
            pg_try(move || {
                let wr = &*w;
                (wr.steps[slot], wr.written[slot])
            })
        }
    }

    fn compact_foreground(
        &mut self,
        entry: usize,
        backpressure: bool,
        fold_high_cd: bool,
        written: &mut u64,
        cd_written: &mut u64,
    ) -> Result<i32, SiftError> {
        let v: *mut RunHostCtx<'_> = self.0;
        let (mut w, mut cd_w) = (*written, *cd_written);
        let (step, w_out, cd_out) = unsafe {
            pg_try(move || {
                let vr = &*v;
                let cd_ptr = if fold_high_cd { &raw mut cd_w } else { ptr::null_mut() };
                let entries = mr_entries(&vr.mr);
                let step = sift_compact_foreground(
                    vr.rel.as_ptr(),
                    vr.spec,
                    &entries[entry],
                    vr.horizon,
                    vr.cut,
                    vr.cx,
                    vr.budget,
                    &mut w,
                    vr.vmode == SIFT_F2_VACUUM_MERGE_ALL,
                    backpressure,
                    cd_ptr,
                );
                (step, w, cd_w)
            })?
        };
        *written = w_out;
        *cd_written = cd_out;
        Ok(step)
    }

    fn delta_work_remains(&mut self, entry: usize) -> Result<bool, SiftError> {
        let v: *mut RunHostCtx<'_> = self.0;
        unsafe {
            pg_try(move || {
                let vr = &*v;
                let entries = mr_entries(&vr.mr);
                delta_work_remains(vr.rel.as_ptr(), vr.spec, &entries[entry])
            })
        }
    }

    fn finish_sweep(&mut self, finished: &[u32]) -> Result<(), SiftError> {
        let v: *mut RunHostCtx<'_> = self.0;
        unsafe {
            let entries = (*v).mr.entries;
            let mut parts: Vec<u64> = finished.iter().map(|&at| (*entries.add(at as usize)).part_id).collect();
            parts.sort_unstable();
            let parts = parts.as_slice();
            pg_try_void(move || {
                let vr = &mut *v;
                if !vr.window.is_null() {
                    pg_free(vr.window);
                    vr.window = ptr::null_mut();
                }
                if !parts.is_empty() {
                    (crate::host::bindings().maint.sift_maint_rel_vacuum_compacted)(vr.rel.oid(), parts);
                }
                sift_f2c_gate_vacuum();
                (crate::host::bindings().crt.sift_mem_trim_os)();
                (crate::host::bindings().crt.sift_mem_release_os)((crate::host::bindings()
                    .maint
                    .sift_maint_worker_budget_bytes)(
                    1, 1
                ));
            })
        }
    }
}

impl VacTailHost for PgVacMainHost<'_, '_> {
    fn fsm_reclaim(&mut self) -> Result<u64, SiftError> {
        let rel = self.0.rel;
        sift_pg_f2_storage::manifest::fsm::rt_release::reclaim_rel(&*rel, false, false)
    }

    fn quarantine_bp(&mut self) -> Result<bool, SiftError> {
        let rel = self.0.rel;
        sift_pg_f2_storage::manifest::fsm::rt_release::under_backpressure(&*rel, 0)
    }

    fn step_spent(&mut self) -> Result<bool, SiftError> {
        pg_try(|| {
            (crate::host::bindings().maint.sift_maint_step_spent)((crate::host::bindings().maint.sift_f2_step_budget)())
        })
    }

    fn merge_neighbours(&mut self) -> Result<(), SiftError> {
        let rel = self.0.rel;
        unsafe {
            pg_try_void(move || {
                let _ = sift_compact_merge_neighbours(rel);
            })
        }
    }

    fn say_deferred(&mut self, written: u64) -> Result<(), SiftError> {
        let info = self.0.info;
        unsafe {
            pg_try_void(move || {
                (crate::host::bindings().maint.sift_vacuum_say_deferred)((&*info).message_level, written)
            })
        }
    }

    fn pace(&mut self) -> Result<(), SiftError> {
        pg_try_void(|| (crate::host::bindings().maint.sift_f2_pace_pay)())
    }

    fn scope_state(&mut self) -> Result<(bool, bool), SiftError> {
        let rel = self.0.rel;
        unsafe {
            pg_try(move || {
                let (mut pw, mut ip, mut lb, mut vw, mut pws, mut mws) = (false, false, false, 0, 0, 0);
                sift_f2v_sweep_env(rel.as_ptr(), &mut pw, &mut ip, &mut lb, &mut vw, &mut pws, &mut mws);
                let ok = !sift_xid_unassignable() && !ip;
                (ok, ok && (crate::host::bindings().scope.sift_f2_scoped)(rel.as_ptr()))
            })
        }
    }

    fn refresh_scopes(&mut self, merged: bool) -> Result<i32, SiftError> {
        let (rel, tr) = (self.0.rel, self.0.tr);
        unsafe {
            pg_try(move || {
                sift_f2_trace_phase(tr.cast(), c"scope".as_ptr());
                if merged {
                    (crate::host::bindings().scope.sift_f2_scope_refresh_merged)(rel.as_ptr())
                } else {
                    (crate::host::bindings().scope.sift_f2_scope_refresh)(rel.as_ptr())
                }
            })
        }
    }

    fn defer_scopes(&mut self, scoped: bool) -> Result<(), SiftError> {
        let rel = self.0.rel;
        unsafe { pg_try_void(move || defer_scopes(rel.as_ptr(), scoped)) }
    }

    fn pack_tails(&mut self) -> Result<i32, SiftError> {
        let rel = self.0.rel;
        unsafe { pg_try(move || sift_compact_pack_tails(rel.as_ptr())) }
    }

    fn reloc_inputs(&mut self) -> Result<RelocInputs, SiftError> {
        let v: *mut RunHostCtx<'_> = self.0;
        unsafe {
            pg_try(move || {
                let vr = &*v;
                let mut meta: CSiftColMeta = FromZeros::new_zeroed();
                sift_f2v_meta_read(vr.rel, &mut meta);
                RelocInputs {
                    reusable: sift_fsm_reusable_blocks(vr.rel),
                    meta_before_dead: vr.meta_before.total_dead,
                    total_l0: meta.total_l0,
                    tuples_removed: (&*vr.stats).tuples_removed,
                    high_water: meta.high_water,
                    has_l0_count: (meta.state_flags & SIFT_META_FLAG_L0_COUNT) != 0,
                }
            })
        }
    }

    fn relocate_tail(&mut self, merged: bool, skip_current: bool) -> Result<bool, SiftError> {
        let v: *mut RunHostCtx<'_> = self.0;
        unsafe {
            pg_try(move || {
                let vr = &*v;
                let mut lock_skipped = false;
                let _ = sift_f2_tail_relocate_ex(SiftF2TailRelocateExArgs {
                    rel: vr.rel,
                    store: &*sift_f2_store_open(vr.rel.as_ptr()),
                    horizon: vr.horizon,
                    _hot_cut: vr.cut.at,
                    skip_scope: merged,
                    keep_dead: sift_f2v_keeps_dead(vr.rel),
                    skip_gen_from: if skip_current { vr.pass_gen_floor } else { 0 },
                    lock_skipped: &mut lock_skipped,
                });
                lock_skipped
            })
        }
    }

    fn rehome_due(&mut self) -> Result<bool, SiftError> {
        let rel = self.0.rel;
        unsafe {
            pg_try(move || {
                sift_f2_tail_rehome_settled(rel)
                    && sift_fsm_reusable_blocks(rel) >= 2 * SIFT_FSM_SLAB_FIRST as u64
                    && sift_manifest_pack_due(rel)
            })
        }
    }

    fn drain_meta_pool(&mut self) -> Result<(), SiftError> {
        let rel = self.0.rel;
        sift_pg_f2_storage::manifest::fsm::rt_release::meta_pool_drain(&*rel)
    }

    fn owe_tail(&mut self) -> Result<bool, SiftError> {
        let info = self.0.info;
        unsafe { pg_try(move || (crate::host::bindings().maint.sift_vacuum_owes)(info, owed_tail, ptr::null())) }
    }

    fn shrink_tail(&mut self) -> Result<(bool, bool), SiftError> {
        let (rel, tr) = (self.0.rel, self.0.tr);
        unsafe { pg_try_void(move || sift_f2_trace_phase(tr.cast(), c"shrink".as_ptr()))? };
        let shrink = sift_pg_f2_storage::manifest::fsm::shrink::tail_shrink(&*rel, false)?;
        Ok((shrink.lock_skipped, shrink.standby_skipped))
    }

    fn reclaim_maintenance(&mut self) -> Result<(), SiftError> {
        let rel = self.0.rel;
        sift_pg_f2_storage::manifest::fsm::rt_reclaim::reclaim_maintenance(&*rel)
    }

    fn clear_asked(&mut self) -> Result<(), SiftError> {
        let rel = self.0.rel;
        pg_try_void(move || sift_f2_vac_clear_asked_rel(rel.oid()))
    }

    fn note_ok(&mut self, changed: bool) -> Result<(), SiftError> {
        let v: *mut RunHostCtx<'_> = self.0;
        unsafe {
            pg_try_void(move || {
                let vr = &mut *v;
                let _ = sift_col_open_meta(vr.rel.as_ptr(), &mut vr.meta_after);
                if sift_f2v_rel_indisvalid(vr.rel) && (changed || vr.meta_after != vr.meta_before) {
                    sift_col_meta_note_ok(vr.rel.as_ptr(), SIFT_JOB_VACUUM, vr.start, false);
                    let _ = sift_col_open_meta(vr.rel.as_ptr(), &mut vr.meta_after);
                }
            })
        }
    }

    fn may_record_clean(&mut self) -> Result<bool, SiftError> {
        let rel = self.0.rel;
        unsafe {
            pg_try(move || {
                let (mut pw, mut ip, mut lb, mut vw, mut pws, mut mws) = (false, false, false, 0, 0, 0);
                sift_f2v_sweep_env(rel.as_ptr(), &mut pw, &mut ip, &mut lb, &mut vw, &mut pws, &mut mws);
                !sift_f2v_is_autovac()
                    && sift_f2v_rel_indisvalid(rel)
                    && !sift_xid_unassignable()
                    && !ip
                    && !(crate::host::bindings().maint.sift_maint_standby_blocks_tail)()
            })
        }
    }

    fn record_clean(&mut self, settled_version: u64) -> Result<(), SiftError> {
        let v: *mut RunHostCtx<'_> = self.0;
        unsafe {
            pg_try_void(move || {
                let vr = &*v;
                clean_maint_record(vr.rel.as_ptr(), &vr.meta_after, &vr.mr, settled_version, vr.cut);
            })
        }
    }

    fn end_run(&mut self, lock_skipped: bool) -> Result<(), SiftError> {
        let v: *mut RunHostCtx<'_> = self.0;
        unsafe {
            pg_try_void(move || {
                let vr = &*v;
                pg_free(vr.mr.entries);
                end_run(v, &vr.meta_after, lock_skipped);
            })
        }
    }
}

pub(crate) unsafe fn run_compact_part_host(
    ctx: &mut RunHostCtx<'_>,
    pctx: &VacCompactPartCtx,
    parts: *const crate::f2::storage::abi::structs::CSiftPartDesc,
    np: c_int,
    ngroups: usize,
    dead_scale: f64,
    written: &mut u64,
    progress: &mut bool,
) -> Result<c_int, SiftError> {
    let (groups, mode, l0_count, keep_dead) = (ctx.groups, pctx.mode, pctx.l0_count as c_int, pctx.keep_dead);
    let (parts, groups) = unsafe { (opt_slice(parts.cast(), np.max(0) as usize), opt_slice(groups, ngroups)) };
    let gs: Vec<VacGroupSummary> = groups
        .iter()
        .enumerate()
        .map(|(index, gr)| unsafe {
            let group = crate::f2::storage::compact::core::CompactGroupRef {
                gens: opt_slice(gr.gens, gr.n.max(0) as usize),
                join: gr.join,
            };
            let is_l0_group = group.is_l0(parts, false, 0.0);
            VacGroupSummary {
                index,
                n: gr.n,
                output_bytes: gr.output_bytes,
                is_join: gr.join,
                keep_level: gr.keep_level,
                runs_in_mode: mode != SIFT_COMPACT_LIGHT || gr.drain_l1 || is_l0_group,
                drains_l0: group.drains_l0(parts, l0_count, keep_dead, dead_scale),
                is_l0_group,
            }
        })
        .collect();
    let mut host = PgVcpHost(ctx);
    run_vac_compact_partition(&mut host, pctx, &gs, written, progress)
}

pub(crate) unsafe fn run_fold_high_cd_host(
    ctx: &mut RunHostCtx<'_>,
    ngens: usize,
    budget: u64,
    worker_paced: bool,
    written: &mut u64,
    progress: &mut bool,
) -> Result<c_int, SiftError> {
    let (rel, spec, e, fold_gens, keep_dead, scoped, horizon, cut, cx) =
        (ctx.rel, ctx.spec, ctx.e, ctx.fold_gens, ctx.keep_dead, ctx.scoped, ctx.horizon, ctx.cut, ctx.cx);
    run_fold_high_cd(
        ngens,
        budget,
        worker_paced,
        written,
        progress,
        || pg_try(|| (crate::host::bindings().maint.sift_pacer_should_yield)(1, 0, GetCurrentTimestamp())),
        |i, prog| {
            vac_delay_point()?;
            let mut p = *prog;
            let (ok, bytes_out, p_out) = unsafe {
                let gen_ptr: *const u64 = &opt_slice(fold_gens, ngens)[i];
                pg_try(move || {
                    let mut res = CSiftCompactResult::default();
                    let ok = sift_f2_vac_compact_group(SiftF2VacCompactGroupArgs {
                        rel: rel.as_ptr(),
                        spec,
                        e,
                        gens: gen_ptr,
                        ngens: 1,
                        action: SIFT_COMPACT_TRY_JOIN,
                        keep_level: true,
                        keep_dead,
                        scoped,
                        horizon,
                        cut,
                        cx,
                        res: &mut res,
                        progress: &mut p,
                    });
                    if ok {
                        sift_f2_trace_step(1, res.bytes_out);
                        sift_f2d_mcxt_reset(cx);
                    }
                    (crate::host::bindings().maint.sift_f2_pace_pay)();
                    (ok, res.bytes_out, p)
                })?
            };
            *prog = p_out;
            Ok((ok, bytes_out))
        },
        || unsafe {
            pg_try(move || {
                let er = &*e;
                let gc = sift_col_delta_gc(rel.as_ptr(), er.part_id, er.key_lo.as_ptr(), horizon);
                if gc.bytes_written > 0 {
                    sift_f2_trace_step(1, gc.bytes_written);
                }
                (gc.bytes_written, gc.gone)
            })
        },
        || unsafe {
            pg_try(move || {
                let er = &*e;
                let mut fresh: CSiftPartitionEntry = FromZeros::new_zeroed();
                sift_manifest_find_entry(rel, er.part_id, er.key_lo.as_ptr(), (&raw mut fresh).cast())
                    && sift_f2_vac_has_high_cd(rel, &fresh)
            })
        },
    )
}

pub(crate) unsafe fn run_hand_off_host(
    ctx: &mut RunHostCtx<'_>,
    entries: &[CSiftPartitionEntry],
    backpressure: bool,
) -> Result<bool, SiftError> {
    let infos: Vec<VacPartInfo> = entries.iter().map(entry_to_info).collect();
    let (rel, spec, mr, horizon, cut) = (ctx.rel, ctx.spec, ctx.mr, ctx.horizon, ctx.cut);
    run_hand_off(
        &infos,
        backpressure,
        |i, bg| unsafe {
            let e = &entries[i];
            pg_try(move || {
                let mut sd = false;
                let n = sift_f2_vac_planned_groups(
                    rel,
                    spec,
                    e,
                    horizon,
                    cut,
                    false,
                    if bg { SIFT_COMPACT_BACKGROUND } else { SIFT_COMPACT_AUTOVACUUM },
                    0,
                    if bg { ptr::null_mut() } else { &mut sd },
                    ptr::null_mut(),
                );
                (n, sd)
            })
        },
        |i| unsafe {
            let e: *const CSiftPartitionEntry = &entries[i];
            pg_try(move || sift_l0_slab_due(rel.as_ptr(), e, horizon).state)
        },
        |i| unsafe {
            let e = &entries[i];
            pg_try(move || sift_f2_vac_has_high_cd(rel, e))
        },
        |i| unsafe {
            let e: *const CSiftPartitionEntry = &entries[i];
            pg_try(move || {
                let er = &*e;
                sift_f2_maint_request(rel.as_ptr(), SIFT_MK_SLAB_FLUSH, er.part_id, er.key_lo.as_ptr())
            })
        },
        |i| unsafe {
            let e = &entries[i];
            pg_try(move || sift_f2_vac_request_compact(rel, e, true))
        },
        |i| unsafe {
            let e: *const CSiftPartitionEntry = &entries[i];
            pg_try_void(move || {
                if !(crate::host::bindings().maint.sift_maint_step_spent)((crate::host::bindings()
                    .maint
                    .sift_f2_step_budget)())
                {
                    let er = &*e;
                    let _ = sift_col_delta_gc(rel.as_ptr(), er.part_id, er.key_lo.as_ptr(), horizon);
                }
            })
        },
        || unsafe { pg_try(move || sift_f2_maint_queue_rewrites(rel, &mr, backpressure)) },
    )
}

pub(crate) unsafe fn run_step_body_host(
    ctx: &mut RunHostCtx<'_>,
    mode: c_int,
    changed: bool,
    budget: u64,
) -> Result<(c_int, bool, bool), SiftError> {
    let mut host = PgVacMainHost(ctx);
    run_vacuum_step_body(&mut host, mode, changed, budget)
}
