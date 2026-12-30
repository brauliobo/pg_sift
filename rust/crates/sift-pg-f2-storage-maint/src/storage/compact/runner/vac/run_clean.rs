use crate::f2::storage::abi::base::{
    CRelFileLocator, pg_alloc, pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_delete,
    sift_f2d_mcxt_reset, sift_f2d_rel_locator, sift_f2d_rel_nblocks,
};
use crate::f2::storage::abi::structs::{
    CSiftCompactCut, CSiftManifestRead, CSiftPartSpec, CSiftPartitionEntry,
};
use crate::f2::storage::compact::vac_orch::CSiftMaintCursor;
use crate::f2::storage::compact::vac_run::{CSiftMaintCleanStamp, scan_clean_entries};
use crate::f2::storage::l0::del::route_slab::sift_pend_del_foldable;
use crate::f2::storage::l0::delvec::api::sift_dv_consolidate;
use crate::f2::storage::l0::ops::l0_api::sift_l0_slab_flush_at;
use crate::f2::storage::part::prune::{sift_f2_hot_cut, sift_f2_rel_cut};
use crate::f2::storage::root::pg_prims::{VacReadGuard, vac_delay_point};
use crate::f2::storage::tier::vac::sift_rs_vac_fsm_reusable;
use crate::host::sift_worker_paced;
use crate::storage::compact::runner::pg_try::{
    PG_EXCLUSIVE_LOCK, PartLockGuard, SIFT_PART_COMPACT, part_pd_head, pg_try, pg_try_void,
    run_pg_call_out,
};
use crate::storage::compact::runner::vac::maint_api::sift_f2_fold_pages;
use crate::storage::compact::runner::vac::run::{run_fold_high_cd_host, run_hand_off_host};
use crate::storage::compact::runner::vac::run_api::*;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_compact::vac::orch::{CleanStampCheck, clean_stamp_matches};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result_out;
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
        for e in opt_slice(mr.entries, mr.n.max(0) as usize) {
            if sift_maint_step_spent(budget) {
                break;
            }
            let slab = sift_l0_slab_due(rel, e, horizon);
            let _ = vac_delay_point();
            if !backpressure && slab.state == SIFT_SLAB_DUE {
                let _ = sift_l0_slab_flush_at(rel, e.part_id, e.key_lo.as_ptr(), spec, slab.head);
            }
            if !sift_maint_step_spent(budget)
                && part_pd_head(rel, e) != INVALID_BLOCK_NUMBER
                && (!sift_f2v_is_autovac()
                    || sift_pend_del_foldable(
                        rel,
                        e.part_id,
                        e.key_lo.as_ptr(),
                        0,
                        false,
                        ptr::null_mut(),
                    ))
            {
                let _ = sift_del_bulk(
                    rel,
                    e.part_id,
                    e.key_lo.as_ptr(),
                    ptr::null(),
                    0,
                    true,
                    spec,
                );
            }
            if !sift_maint_step_spent(budget) {
                let _ = sift_dv_consolidate(rel, e.part_id, e.key_lo.as_ptr());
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
        let part_ref = &*partition;
        let spec_ref = &*spec;
        let mut entry: CSiftPartitionEntry = FromZeros::new_zeroed();
        if !sift_manifest_find_entry(rel, part_ref.part_id, part_ref.key_lo.as_ptr(), &mut entry) {
            return false;
        }
        let (mut npages, mut flags, mut head) = (0u32, 0u16, 0u32);
        sift_f2v_read_col_delta_anchor(rel, &entry, &mut npages, &mut flags, &mut head);
        if head == INVALID_BLOCK_NUMBER {
            return false;
        }
        !sift_f2v_rel_is_index(rel)
            || !spec_ref.preagg_decl.is_null()
            || !spec_ref.kll.is_null()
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
        let f_ref = &*f;
        let entry_s = opt_slice(entries, hdr.n.max(0) as usize);
        for e in entry_s {
            if sift_compact_foreground(
                rel,
                &f_ref.spec,
                e,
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
        let live = CleanStampCheck {
            manifest_version: meta.manifest_version,
            next_gen: meta.next_gen,
            scope_dir_gen: meta.scope_dir_gen,
            tier_dir_gen: meta.tier_dir_gen,
            state_flags: meta.state_flags,
            npartitions: meta.npartitions,
            high_water: meta.high_water,
            total_dead: meta.total_dead,
            jrnl_blk: meta.jrnl_blk,
            failures_consec: meta.failures_consec,
            nblocks: sift_f2d_rel_nblocks(rel),
            meta_free: fs.meta_free as u32,
            quarantine_blocks: fs.quarantine_blocks,
            struct_pending_blocks: fs.struct_pending_blocks,
            reusable_blocks: fsm_reusable_from_stats(&fs),
            cut_at: cut.at,
        };
        if !clean_stamp_matches(
            &live,
            clean.manifest_version,
            clean.next_gen,
            clean.scope_dir_gen,
            clean.tier_dir_gen,
            clean.state_flags,
            clean.npartitions,
            clean.high_water,
            clean.meta_free,
            clean.reusable_blocks,
            clean.hot_cut,
            clean.has_hot_parts,
            INVALID_BLOCK_NUMBER,
        ) {
            return false;
        }
        if sift_col_track_on(rel) {
            let _ = sift_f2_track_seal_step(rel, false, !sift_f2v_is_autovac(), 0);
            let mut after: CSiftColMeta = FromZeros::new_zeroed();
            sift_f2v_meta_read(rel, &mut after);
            let b1 = opt_slice((&raw const meta).cast::<u8>(), size_of::<CSiftColMeta>());
            let b2 = opt_slice((&raw const after).cast::<u8>(), size_of::<CSiftColMeta>());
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
        let Some(has_hot) = scan_clean_entries(
            opt_slice(r.entries, r.n.max(0) as usize),
            SIFT_PARTENTRY_HOT_ACTIVE | SIFT_PARTENTRY_HAS_HOT_PART,
        ) else {
            return;
        };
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
        let stats = &mut *vr.stats;
        stats.num_pages = sift_f2d_rel_nblocks(vr.rel);
        stats.num_index_tuples = (meta.total_rows - meta.total_dead) as f64;
        sift_f2_say_vacuum(
            vr.tr,
            (&*vr.info).message_level,
            stats.tuples_removed,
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
        pg_result_out(rel, false, |ok_out| {
            *ok_out = run_hand_off_host(
                &mut hctx,
                opt_slice(mr.entries, mr.n.max(0) as usize),
                backpressure,
            )?;
            Ok(())
        })
    }
}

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
        let step = pg_result_out(rel, SIFT_MSTEP_DONE, |out| {
            *out = run_fold_high_cd_host(
                &mut hctx,
                n.max(0) as usize,
                budget,
                sift_worker_paced(),
                &mut *written,
                &mut *progress,
            )?;
            Ok(())
        });
        pg_free(gens);
        pg_free(parts);
        step
    }
}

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
    unsafe {
        run_pg_call_out(rel, SIFT_MSTEP_DONE, || {
            sift_f2v_visit(2);
            let caller = sift_f2d_current_mcxt();
            let plan_cx =
                pg_try(move || sift_mem_allocset_create(caller, c"sift compaction plan".as_ptr()))?;
            let _plan_owned =
                crate::storage::compact::runner::pg_try::McxtOwnedGuard::new(plan_cx, false);
            let init_ref = &*initial;
            let part_id = init_ref.part_id;
            let key_lo = init_ref.key_lo.as_ptr();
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
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(plan_cx);
                    let mut e: CSiftPartitionEntry = FromZeros::new_zeroed();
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
                    drop(_mcxt);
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
        (&mut *cursor).active = sift_f2_tail_relocate_ex(SiftF2TailRelocateExArgs {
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
