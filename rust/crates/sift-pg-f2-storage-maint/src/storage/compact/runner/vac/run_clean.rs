use crate::f2::storage::abi::base::{
    CRelFileLocator, pg_alloc, pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_delete,
    sift_f2d_mcxt_reset, sift_f2d_mcxt_switch, sift_f2d_rel_locator, sift_f2d_rel_nblocks,
};
use crate::f2::storage::abi::structs::{
    CSiftCompactCut, CSiftManifestRead, CSiftPartSpec, CSiftPartitionEntry,
};
use crate::f2::storage::compact::vac_orch::CSiftMaintCursor;
use crate::f2::storage::compact::vac_run::{
    CSiftMaintCleanStamp, SiftRsVacCleanAndRelocArgs, sift_rs_vac_clean_and_reloc,
    sift_rs_vac_fold_high_cd, sift_rs_vac_hand_off,
};
use crate::f2::storage::l0::del::route_slab::sift_pend_del_foldable;
use crate::f2::storage::l0::delvec::api::sift_dv_consolidate;
use crate::f2::storage::l0::ops::l0_api::sift_l0_slab_flush_at;
use crate::f2::storage::part::prune::{sift_f2_hot_cut, sift_f2_rel_cut};
use crate::f2::storage::root::pg_prims::{VacReadGuard, sift_f2_pg_vac_delay_point_try};
use crate::f2::storage::tier::vac::sift_rs_vac_fsm_reusable;
use crate::host::sift_worker_paced;
use crate::storage::compact::runner::pg_try::{
    PG_EXCLUSIVE_LOCK, PartLockGuard, SIFT_PART_COMPACT, part_pd_head, pg_try, pg_try_void,
    run_pg_call_out,
};
use crate::storage::compact::runner::vac::maint_api::sift_f2_fold_pages;
use crate::storage::compact::runner::vac::run_api::*;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn settle_due(
    rel: *mut HostRel,
    spec: *const CSiftPartSpec,
    horizon: u64,
    backpressure: bool,
) {
    unsafe {
        let mr = sift_manifest_read_range(rel, ptr::null(), ptr::null());
        let budget = sift_f2_step_budget();
        for i in 0..mr.n.max(0) as usize {
            if sift_maint_step_spent(budget) {
                break;
            }
            let e = mr.entries.add(i);
            let slab = sift_l0_slab_due(rel, e, horizon);
            let mut eb = sift_abi::SiftErrBuf::default();
            let _ = sift_f2_pg_vac_delay_point_try(&mut eb);
            if !backpressure && slab.state == SIFT_SLAB_DUE {
                let _ =
                    sift_l0_slab_flush_at(rel, (*e).part_id, (*e).key_lo.as_ptr(), spec, slab.head);
            }
            if !sift_maint_step_spent(budget)
                && part_pd_head(rel, e) != INVALID_BLOCK_NUMBER
                && (!sift_f2v_is_autovac()
                    || sift_pend_del_foldable(
                        rel,
                        (*e).part_id,
                        (*e).key_lo.as_ptr(),
                        0,
                        false,
                        ptr::null_mut(),
                    ))
            {
                let _ = sift_del_bulk(
                    rel,
                    (*e).part_id,
                    (*e).key_lo.as_ptr(),
                    ptr::null(),
                    0,
                    true,
                    spec,
                );
            }
            if !sift_maint_step_spent(budget) {
                let _ = sift_dv_consolidate(rel, (*e).part_id, (*e).key_lo.as_ptr());
            }
            sift_f2_pace_pay();
        }
        pg_free(mr.entries);
    }
}
pub(crate) unsafe fn delta_work_remains(
    rel: *mut HostRel,
    spec: *const CSiftPartSpec,
    partition: *const CSiftPartitionEntry,
) -> bool {
    unsafe {
        let mut entry: CSiftPartitionEntry = FromZeros::new_zeroed();
        if !sift_manifest_find_entry(
            rel,
            (*partition).part_id,
            (*partition).key_lo.as_ptr(),
            &mut entry,
        ) {
            return false;
        }
        let (mut npages, mut flags, mut head) = (0u32, 0u16, 0u32);
        sift_f2v_read_col_delta_anchor(rel, &entry, &mut npages, &mut flags, &mut head);
        if head == INVALID_BLOCK_NUMBER {
            return false;
        }
        !sift_f2v_rel_is_index(rel)
            || !(*spec).preagg_decl.is_null()
            || !(*spec).kll.is_null()
            || sift_f2_fold_due_raw(rel, npages, flags, entry.total_bytes)
    }
}
#[repr(C)]
pub(crate) struct OwedCompactHdr {
    pub(crate) n: c_int,
    _pad: u32,
}
pub(crate) unsafe extern "C" fn owed_lookup_compact(
    rel: *mut HostRel,
    arg: *const c_void,
    _level: c_int,
) {
    unsafe {
        let hdr = &*arg.cast::<OwedCompactHdr>();
        let entries = arg
            .byte_add(size_of::<OwedCompactHdr>())
            .cast::<CSiftPartitionEntry>();
        let f = sift_f2_rel(rel);
        let horizon = sift_standby_safe_horizon(rel, false);
        let cut_raw = sift_f2_rel_cut(f.cast());
        let cut: CSiftCompactCut = ptr::read((&raw const cut_raw).cast());
        let cx =
            sift_mem_allocset_create(sift_f2d_current_mcxt(), c"sift owed compaction".as_ptr());
        let (mut written, mut folded) = (0u64, 0u64);
        for i in 0..hdr.n.max(0) as usize {
            if sift_compact_foreground(SiftCompactForegroundArgs {
                rel,
                spec: &(*f).spec,
                initial: entries.add(i),
                horizon,
                cut,
                cx,
                budget: sift_vacuum_rewrite_budget(false),
                written: &mut written,
                all: false,
                l0_only: false,
                cd_written: &mut folded,
            }) == SIFT_MSTEP_MORE
            {
                break;
            }
        }
        sift_f2d_mcxt_delete(cx);
    }
}
pub(crate) unsafe fn defer_scopes(rel: *mut HostRel, scoped: bool) {
    unsafe {
        if scoped {
            let _ = sift_f2_scope_request_refresh(rel);
        }
        sift_f2s_bridge_prune(rel);
    }
}
pub(crate) unsafe extern "C" fn owed_tail(rel: *mut HostRel, _arg: *const c_void, _level: c_int) {
    unsafe {
        let mut skip_scope = false;
        let scoped = sift_f2_scoped(rel);
        let backpressure = sift_fsm_quarantine_backpressure(rel);
        if scoped && !backpressure {
            skip_scope = sift_f2_scope_refresh(rel) > 0;
        } else {
            defer_scopes(rel, scoped);
        }
        let _ = sift_fsm_tail_shrink(rel, false);
        let _ = sift_f2_tail_relocate_ex(SiftF2TailRelocateExArgs {
            rel,
            store: sift_f2_store_open(rel),
            horizon: sift_standby_safe_horizon(rel, false),
            _hot_cut: sift_f2_hot_cut(sift_f2_rel(rel).cast()),
            skip_scope,
            keep_dead: false,
            skip_gen_from: 0,
            lock_skipped: ptr::null_mut(),
        });
        let _ = sift_fsm_tail_shrink(rel, false);
    }
}
fn fsm_reusable_from_stats(fs: &CSiftFsmStats) -> u64 {
    unsafe {
        pg_global::result_out(0u64, |reusable| {
            sift_rs_vac_fsm_reusable(
                opt_slice(fs.class_blocks.as_ptr(), SIFT_FSM_NCLASSES.max(0) as usize),
                reusable,
            )
        })
    }
}
pub(crate) unsafe fn clean_maint_fast_path(
    rel: *mut HostRel,
    mode: c_int,
    changed: bool,
    cut: CSiftCompactCut,
    meta_out: &mut CSiftColMeta,
) -> bool {
    unsafe {
        if mode == SIFT_F2_VACUUM_MERGE_ALL
            || changed
            || !sift_f2v_rel_indisvalid(rel)
            || sift_f2_scoped(rel)
        {
            return false;
        }
        let mut loc = CRelFileLocator::default();
        sift_f2d_rel_locator(rel, &mut loc);
        let mut clean = CSiftMaintCleanStamp::default();
        if !sift_maint_clean_get(
            loc.db_oid,
            loc.spc_oid,
            loc.rel_number,
            (&raw mut clean).cast(),
        ) {
            return false;
        }
        let mut meta: CSiftColMeta = FromZeros::new_zeroed();
        sift_f2v_meta_read(rel, &mut meta);
        if sift_fsm_sweep_due(rel) || sift_f2v_has_tier_or_ttl(rel) {
            return false;
        }
        let fs = sift_fsm_stats_fast(rel);
        let u = [
            meta.manifest_version,
            meta.next_gen,
            meta.scope_dir_gen,
            meta.tier_dir_gen,
            u64::from(meta.state_flags),
            u64::from(meta.npartitions),
            u64::from(meta.high_water),
            meta.total_dead,
            u64::from(meta.jrnl_blk),
            u64::from(meta.failures_consec),
            u64::from(sift_f2d_rel_nblocks(rel)),
            fs.meta_free,
            fs.quarantine_blocks,
            fs.struct_pending_blocks,
            fsm_reusable_from_stats(&fs),
        ];
        let i0 = cut.at;
        let matched = pg_result_out(rel, false, |m_out| {
            sift_rs_vac_clean_and_reloc(SiftRsVacCleanAndRelocArgs {
                clean: &clean,
                entries: ptr::null(),
                nentries: 0,
                hot_mask: 0,
                op: 0,
                u_args: u.as_ptr(),
                i_args: &i0,
                out_b0: m_out,
                out_b1: ptr::null_mut(),
            })
        });
        if !matched {
            return false;
        }
        if sift_col_track_on(rel) {
            let _ = sift_f2_track_seal_step(rel, false, !sift_f2v_is_autovac(), 0);
            let mut after: CSiftColMeta = FromZeros::new_zeroed();
            sift_f2v_meta_read(rel, &mut after);
            let b1 = core::slice::from_raw_parts(
                (&raw const meta).cast::<u8>(),
                size_of::<CSiftColMeta>(),
            );
            let b2 = core::slice::from_raw_parts(
                (&raw const after).cast::<u8>(),
                size_of::<CSiftColMeta>(),
            );
            if b1 != b2 {
                return false;
            }
        }
        *meta_out = meta;
        true
    }
}
pub(crate) unsafe fn clean_maint_record(
    rel: *mut HostRel,
    meta: &CSiftColMeta,
    mr: &CSiftManifestRead,
    settled_version: u64,
    cut: CSiftCompactCut,
) {
    unsafe {
        let (m, r) = (&*meta, &*mr);
        if settled_version == 0
            || sift_f2_scoped(rel)
            || m.manifest_version != settled_version
            || r.version != settled_version
            || m.total_dead != 0
            || m.jrnl_blk != INVALID_BLOCK_NUMBER
            || m.failures_consec != 0
            || sift_f2d_rel_nblocks(rel) > m.high_water
            || sift_fsm_sweep_due(rel)
            || sift_f2v_has_tier_or_ttl(rel)
        {
            return;
        }
        let (mut all_clean, mut has_hot) = (false, false);
        pg_result(rel, || {
            sift_rs_vac_clean_and_reloc(SiftRsVacCleanAndRelocArgs {
                clean: ptr::null(),
                entries: r.entries,
                nentries: r.n,
                hot_mask: SIFT_PARTENTRY_HOT_ACTIVE | SIFT_PARTENTRY_HAS_HOT_PART,
                op: 1,
                u_args: ptr::null(),
                i_args: ptr::null(),
                out_b0: &mut all_clean,
                out_b1: &mut has_hot,
            })
        });
        if !all_clean {
            return;
        }
        let fs = sift_fsm_stats_fast(rel);
        if fs.quarantine_blocks != 0 || fs.struct_pending_blocks != 0 {
            return;
        }
        let mut loc = CRelFileLocator::default();
        sift_f2d_rel_locator(rel, &mut loc);
        let stamp = CSiftMaintCleanStamp {
            db: loc.db_oid,
            spc: loc.spc_oid,
            relnum: loc.rel_number,
            high_water: m.high_water,
            manifest_version: m.manifest_version,
            next_gen: m.next_gen,
            scope_dir_gen: m.scope_dir_gen,
            tier_dir_gen: m.tier_dir_gen,
            reusable_blocks: fsm_reusable_from_stats(&fs),
            hot_cut: cut.at,
            state_flags: m.state_flags,
            npartitions: m.npartitions,
            meta_free: fs.meta_free as u32,
            has_hot_parts: has_hot,
            _pad: [0; 3],
        };
        sift_maint_clean_set((&raw const stamp).cast());
    }
}
pub(crate) unsafe fn end_run(v: *mut RunHostCtx, meta: &CSiftColMeta, lock_skipped: bool) {
    unsafe {
        let vr = &mut *v;
        (*vr.stats).num_pages = sift_f2d_rel_nblocks(vr.rel);
        (*vr.stats).num_index_tuples = ((*meta).total_rows - (*meta).total_dead) as f64;
        sift_f2_say_vacuum(
            vr.tr,
            (*vr.info).message_level,
            (*vr.stats).tuples_removed,
            lock_skipped,
        );
        sift_f2_trace_end(vr.tr.cast());
        sift_f2_pace_pay();
    }
}
pub(crate) unsafe fn hand_off_entries(
    rel: *mut HostRel,
    spec: *const CSiftPartSpec,
    mr: &CSiftManifestRead,
    horizon: u64,
    cut: CSiftCompactCut,
    backpressure: bool,
) -> bool {
    unsafe {
        if !sift_f2v_is_autovac() || !sift_maint_here_available() {
            return false;
        }
        let mut hctx = RunHostCtx::base(rel, spec, horizon, cut);
        hctx.mr = *mr;
        hctx.backpressure = backpressure;
        let mut ok = false;
        pg_result(rel, || {
            sift_rs_vac_hand_off(
                (&raw mut hctx).cast(),
                opt_slice(mr.entries, mr.n.max(0) as usize),
                backpressure,
                &mut ok,
            )
        });
        ok
    }
}
#[derive(Debug)]
pub struct SiftF2VacFoldHighCdArgs {
    pub rel: *mut HostRel,
    pub spec: *const CSiftPartSpec,
    pub e: *const CSiftPartitionEntry,
    pub horizon: u64,
    pub cut: CSiftCompactCut,
    pub cx: *mut HostMemCtx,
    pub written: *mut u64,
    pub keep_dead: bool,
    pub progress: *mut bool,
}
pub unsafe fn sift_f2_vac_fold_high_cd(
    SiftF2VacFoldHighCdArgs {
        rel,
        spec,
        e,
        horizon,
        cut,
        cx,
        written,
        keep_dead,
        progress,
    }: SiftF2VacFoldHighCdArgs,
) -> c_int {
    unsafe {
        let (mut _mp, mut budget, mut _l0) = (0u32, 0u64, 0u32);
        sift_f2v_limits_cd_fold(&mut _mp, &mut budget, &mut _l0);
        let mut np: c_int = 0;
        let parts = sift_manifest_read_parts(rel, e, &mut np);
        let gens = pg_alloc(
            ptr::null_mut(),
            (np.max(1) as usize) * size_of::<u64>(),
            false,
        )
        .cast::<u64>();
        let n = sift_col_delta_fold_gens(PgTryFoldGensArgs {
            rel,
            e,
            parts,
            np,
            horizon,
            all: false,
            out: gens,
            limit: 0,
        });
        let mut hctx = RunHostCtx::base(rel, spec, horizon, cut);
        hctx.e = e;
        hctx.cx = cx;
        hctx.fold_gens = gens;
        hctx.keep_dead = keep_dead;
        hctx.scoped = n > 0 && sift_f2s_bridge_needed(rel);
        let mut step = SIFT_MSTEP_DONE;
        pg_result(rel, || {
            sift_rs_vac_fold_high_cd(
                (&raw mut hctx).cast(),
                n,
                budget,
                sift_worker_paced(),
                written,
                progress,
                &mut step,
            )
        });
        pg_free(gens);
        pg_free(parts);
        step
    }
}
#[derive(Debug)]
pub struct SiftCompactForegroundArgs {
    pub rel: *mut HostRel,
    pub spec: *const CSiftPartSpec,
    pub initial: *const CSiftPartitionEntry,
    pub horizon: u64,
    pub cut: CSiftCompactCut,
    pub cx: *mut HostMemCtx,
    pub budget: u64,
    pub written: *mut u64,
    pub all: bool,
    pub l0_only: bool,
    pub cd_written: *mut u64,
}
pub unsafe fn sift_compact_foreground(
    SiftCompactForegroundArgs {
        rel,
        spec,
        initial,
        horizon,
        cut,
        cx,
        budget,
        written,
        all,
        l0_only,
        cd_written,
    }: SiftCompactForegroundArgs,
) -> c_int {
    unsafe {
        run_pg_call_out(rel, SIFT_MSTEP_DONE, || {
            sift_f2v_visit(2);
            let caller = sift_f2d_current_mcxt();
            let plan_cx =
                pg_try(move || sift_mem_allocset_create(caller, c"sift compaction plan".as_ptr()))?;
            let _plan_owned =
                crate::storage::compact::runner::pg_try::McxtOwnedGuard::new(plan_cx, false);
            let part_id = (*initial).part_id;
            let key_lo = (*initial).key_lo.as_ptr();
            pg_try_void(move || {
                let _ = sift_part_lock_acquire(
                    rel,
                    part_id as u32,
                    SIFT_PART_COMPACT,
                    PG_EXCLUSIVE_LOCK,
                    false,
                );
            })?;
            let _part_lock = PartLockGuard::adopt(rel, part_id, SIFT_PART_COMPACT);
            let _vac = VacReadGuard::begin(rel)?;
            let mut step = SIFT_MSTEP_DONE;
            if !cd_written.is_null() {
                let mut step_out = step;
                let mut prog_out = false;
                let step_p = &raw mut step_out;
                let prog_p = &raw mut prog_out;
                pg_try_void(move || {
                    let mut e: CSiftPartitionEntry = FromZeros::new_zeroed();
                    if sift_manifest_find_entry(rel, part_id, key_lo, &mut e)
                        && sift_f2_fold_pages(rel, &e) >= SIFT_COL_DELTA_FOLD_MAX_PAGES
                    {
                        *step_p = sift_f2_vac_fold_high_cd(SiftF2VacFoldHighCdArgs {
                            rel,
                            spec,
                            e: &e,
                            horizon,
                            cut,
                            cx,
                            written: cd_written,
                            keep_dead: false,
                            progress: prog_p,
                        });
                    }
                })?;
                step = step_out;
            }
            while step == SIFT_MSTEP_DONE {
                let mut next_step = step;
                let mut prog = false;
                let ns_p = &raw mut next_step;
                let pr_p = &raw mut prog;
                pg_try_void(move || {
                    let old = sift_f2d_mcxt_switch(plan_cx);
                    let mut e: CSiftPartitionEntry = FromZeros::new_zeroed();
                    if sift_manifest_find_entry(rel, part_id, key_lo, &mut e) {
                        *ns_p = sift_f2_vac_compact_partition(SiftF2VacCompactPartitionArgs {
                            rel,
                            spec,
                            e: &e,
                            horizon,
                            cut,
                            cx,
                            budget,
                            written,
                            paced: ptr::null(),
                            all,
                            l0_only,
                            keep_dead: false,
                            compact: 0,
                            progress: pr_p,
                        });
                    }
                    sift_f2d_mcxt_switch(old);
                    sift_f2d_mcxt_reset(plan_cx);
                })?;
                step = next_step;
                if !prog {
                    break;
                }
            }
            Ok(step)
        })
    }
}
pub(crate) unsafe fn sift_f2_vac_shrink_tail(
    rel: *mut HostRel,
    horizon: u64,
    hot_cut: i64,
    cursor: *mut CSiftMaintCursor,
) -> CSiftTailShrinkResult {
    unsafe {
        sift_maint_stage(TRUNCATE_PHASE as u32, 0, 2);
        let shrink = sift_fsm_tail_shrink(rel, false);
        if shrink.standby_skipped {
            return shrink;
        }
        sift_maint_stage(SIFT_PHASE_RELOCATE as u32, 0, 0);
        let mut reloc_busy = false;
        (*cursor).active = sift_f2_tail_relocate_ex(SiftF2TailRelocateExArgs {
            rel,
            store: sift_f2_store_open(rel),
            horizon,
            _hot_cut: hot_cut,
            skip_scope: false,
            keep_dead: false,
            skip_gen_from: 0,
            lock_skipped: &mut reloc_busy,
        });
        sift_maint_stage(TRUNCATE_PHASE as u32, 1, 2);
        let mut end = sift_fsm_tail_shrink(rel, false);
        if end.standby_skipped {
            return end;
        }
        if reloc_busy {
            end.lock_skipped = true;
        }
        end
    }
}
