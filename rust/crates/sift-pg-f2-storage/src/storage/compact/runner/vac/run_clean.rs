//! Vacuum settle, clean-stamp, and owed-work helpers split from `vac_run_api.rs`.

//! `vac_run_op_try` dispatcher and helpers split from `vac_run_api.rs`.

//! Direct C-ABI entrypoints & `vac_run_op_try` dispatcher replacing `src/col/f2/vacuum/run.c` (989 C LOC).

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::frame::pg_result_out;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};

use crate::f2::storage::abi::base::{
    CRelFileLocator, pg_alloc, pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_delete,
    sift_f2d_mcxt_reset, sift_f2d_mcxt_switch, sift_f2d_rel_locator, sift_f2d_rel_nblocks,
};
use crate::f2::storage::abi::structs::{
    CSiftCompactCut, CSiftManifestRead, CSiftPartSpec, CSiftPartitionEntry,
};
use crate::f2::storage::compact::vac_orch::CSiftMaintCursor;
use crate::f2::storage::compact::vac_run::{
    CSiftMaintCleanStamp, sift_rs_vac_clean_and_reloc, sift_rs_vac_fold_high_cd,
    sift_rs_vac_hand_off,
};
use crate::f2::storage::l0::del::route_slab::sift_pend_del_foldable;
use crate::f2::storage::l0::delvec::api::sift_dv_consolidate;
use crate::f2::storage::l0::ops::l0_api::sift_l0_slab_flush_at;
use crate::f2::storage::part::prune::{sift_f2_hot_cut, sift_f2_rel_cut};
use crate::f2::storage::root::pg_prims::{VacReadGuard, sift_f2_pg_vac_delay_point_try};
use crate::f2::storage::tier::vac::sift_rs_vac_fsm_reusable;
use crate::host::sift_worker_paced;

use crate::storage::compact::runner::pg_try::PG_EXCLUSIVE_LOCK;
use crate::storage::compact::runner::pg_try::PartLockGuard;
use crate::storage::compact::runner::pg_try::SIFT_PART_COMPACT;
use crate::storage::compact::runner::pg_try::pg_try;
use crate::storage::compact::runner::pg_try::pg_try_void;
use crate::storage::compact::runner::pg_try::run_pg_call_out;
use crate::storage::compact::runner::vac::maint_api::sift_f2_fold_pages;

use crate::storage::compact::runner::pg_try::part_pd_head;
use crate::storage::compact::runner::vac::run_api::*;

pub(crate) unsafe fn settle_due(
    rel: *mut HostRel,
    spec: *const CSiftPartSpec,
    horizon: u64,
    backpressure: bool,
) {
    // SAFETY: flushes due slabs, folds pending deletes, consolidates DVs within step budget.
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
    // SAFETY: re-reads partition col_delta anchor and checks fold-due.
    unsafe {
        let mut entry: CSiftPartitionEntry = zeroed();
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

/// # Safety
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
    // SAFETY: runs foreground compactions on owed partition entries.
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
            if sift_compact_foreground(
                rel,
                &(*f).spec,
                entries.add(i),
                horizon,
                cut,
                cx,
                sift_vacuum_rewrite_budget(false),
                &mut written,
                false,
                false,
                &mut folded,
            ) == SIFT_MSTEP_MORE
            {
                break;
            }
        }
        sift_f2d_mcxt_delete(cx);
    }
}

pub(crate) unsafe fn defer_scopes(rel: *mut HostRel, scoped: bool) {
    // SAFETY: defers scope refresh and prunes bridge.
    unsafe {
        if scoped {
            let _ = sift_f2_scope_request_refresh(rel);
        }
        sift_f2s_bridge_prune(rel);
    }
}

pub(crate) unsafe extern "C" fn owed_tail(rel: *mut HostRel, _arg: *const c_void, _level: c_int) {
    // SAFETY: executes deferred scope refresh + tail shrink/relocate.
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
        let _ = sift_f2_tail_relocate_ex(
            rel,
            sift_f2_store_open(rel),
            sift_standby_safe_horizon(rel, false),
            sift_f2_hot_cut(sift_f2_rel(rel).cast()),
            skip_scope,
            false,
            0,
            ptr::null_mut(),
        );
        let _ = sift_fsm_tail_shrink(rel, false);
    }
}

fn fsm_reusable_from_stats(fs: &CSiftFsmStats) -> u64 {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        pg_result_out(ptr::null_mut(), 0u64, |reusable| {
            sift_rs_vac_fsm_reusable(fs.class_blocks.as_ptr(), SIFT_FSM_NCLASSES, reusable)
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
    // SAFETY: checks clean maintenance stamp against current metapage & FSM stats.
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
        let mut meta: CSiftColMeta = zeroed();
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
            sift_rs_vac_clean_and_reloc(
                &clean,
                ptr::null(),
                0,
                0,
                0,
                u.as_ptr(),
                &i0,
                m_out,
                ptr::null_mut(),
            )
        });
        if !matched {
            return false;
        }
        if sift_col_track_on(rel) {
            let _ = sift_f2_track_seal_step(rel, false, !sift_f2v_is_autovac(), 0);
            let mut after: CSiftColMeta = zeroed();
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
    // SAFETY: records clean stamp when all partitions and FSM are completely clean.
    unsafe {
        let m = &*meta;
        let r = &*mr;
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
            sift_rs_vac_clean_and_reloc(
                ptr::null(),
                r.entries,
                r.n,
                SIFT_PARTENTRY_HOT_ACTIVE | SIFT_PARTENTRY_HAS_HOT_PART,
                1,
                ptr::null(),
                ptr::null(),
                &mut all_clean,
                &mut has_hot,
            )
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
    // SAFETY: updates PG stats, pops errctx, logs trace.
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
        sift_f2_trace_end(vr.tr);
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
    // SAFETY: hands off autovacuum partition work to background maintenance queue.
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
                mr.entries,
                mr.n,
                backpressure,
                &mut ok,
            )
        });
        ok
    }
}

/// Caller upholds PostgreSQL C-ABI invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2_vac_fold_high_cd(
    rel: *mut HostRel,
    spec: *const CSiftPartSpec,
    e: *const CSiftPartitionEntry,
    horizon: u64,
    cut: CSiftCompactCut,
    cx: *mut HostMemCtx,
    written: *mut u64,
    keep_dead: bool,
    progress: *mut bool,
) -> c_int {
    // SAFETY: zero live `Drop` locals across `pg_rs_call`.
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
        let n = sift_col_delta_fold_gens(rel, e, parts, np, horizon, false, gens, 0);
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

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_compact_foreground(
    rel: *mut HostRel,
    spec: *const CSiftPartSpec,
    initial: *const CSiftPartitionEntry,
    horizon: u64,
    cut: CSiftCompactCut,
    cx: *mut HostMemCtx,
    budget: u64,
    written: *mut u64,
    all: bool,
    l0_only: bool,
    cd_written: *mut u64,
) -> c_int {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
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
                    let mut e: CSiftPartitionEntry = zeroed();
                    if sift_manifest_find_entry(rel, part_id, key_lo, &mut e)
                        && sift_f2_fold_pages(rel, &e) >= SIFT_COL_DELTA_FOLD_MAX_PAGES
                    {
                        *step_p = sift_f2_vac_fold_high_cd(
                            rel, spec, &e, horizon, cut, cx, cd_written, false, prog_p,
                        );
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
                    let mut e: CSiftPartitionEntry = zeroed();
                    if sift_manifest_find_entry(rel, part_id, key_lo, &mut e) {
                        *ns_p = sift_f2_vac_compact_partition(
                            rel,
                            spec,
                            &e,
                            horizon,
                            cut,
                            cx,
                            budget,
                            written,
                            ptr::null(),
                            all,
                            l0_only,
                            false,
                            0,
                            pr_p,
                        );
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

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants.
pub(crate) unsafe fn sift_f2_vac_shrink_tail(
    rel: *mut HostRel,
    horizon: u64,
    hot_cut: i64,
    cursor: *mut CSiftMaintCursor,
) -> CSiftTailShrinkResult {
    // SAFETY: zero live `Drop` locals across throwing PG/FSM calls.
    unsafe {
        sift_maint_stage(TRUNCATE_PHASE as u32, 0, 2);
        let shrink = sift_fsm_tail_shrink(rel, false);
        if shrink.standby_skipped {
            return shrink;
        }
        sift_maint_stage(SIFT_PHASE_RELOCATE as u32, 0, 0);
        let mut reloc_busy = false;
        (*cursor).active = sift_f2_tail_relocate_ex(
            rel,
            sift_f2_store_open(rel),
            horizon,
            hot_cut,
            false,
            false,
            0,
            &mut reloc_busy,
        );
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
