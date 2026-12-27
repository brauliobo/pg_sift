//! `OnlineHost` implementation for `PgCompact`.

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_compact::sink::SettledRows;
use sift_f2_compact::write_outputs::{Deletes, OnlineHost, OnlinePlan};
use sift_host::SiftError;

use crate::f2::storage::abi::base::{
    CExtent, pg_alloc, pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_delete, sift_f2d_mcxt_switch,
};
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::compact::epoch::sift_epoch_bounds_hold;
use crate::f2::storage::compact::exec::CSiftCompactDeletes;
use crate::f2::storage::compact::exec_core::adopt_api::{
    sift_compact_adopt_deletes, sift_compact_collect_meanwhile, sift_compact_collect_settled_dead,
    sift_compact_collect_unsettled_dead,
};
use crate::f2::storage::compact::exec_core::part_io::{
    sift_compact_preagg_slack, sift_compact_release_outputs,
};
use crate::f2::storage::compact::exec_core::pg_try::{
    CSiftCompactIn, PG_EXCLUSIVE_LOCK, SIFT_F2_LINEAGE_LOCK_BLKNO, SIFT_F2_SPLIT_LOCK_BLKNO,
    SIFT_PART_CHANGE, pg_try, pg_try_void, sift_f2c_compact_visit, sift_f2c_holdoff_count,
    sift_f2c_page_lock, sift_maint_par_commit_lock,
};
use crate::f2::storage::compact::exec_core::xform_lineage_api::sift_transform_inline_ok;
use crate::f2::storage::compact::exec_core::xform_log_api::{
    sift_transform_commit, sift_transform_dep_hint_begin, sift_transform_needed,
};
use crate::f2::storage::compact::exec_core::{
    sift_compact_any_packed_slot, sift_compact_read_inputs,
};
use crate::f2::storage::compact::sink::*;
use crate::f2::storage::l0::delvec::api::{sift_dv_extents_push, sift_dv_read, sift_dv_stream_len};
use crate::f2::storage::root::entry::sift_f2_spec_key_sig;
use crate::host::sift_xid_horizon_init;
use sift_pg_core::sys::common::CFullTransactionId;

impl PgCompact<'_> {
    fn collect_dead_rows(
        &mut self,
        input: usize,
        settled: &SettledRows,
        unsettled: bool,
    ) -> Result<(), SiftError> {
        let table = self.settled_table(input, settled);
        let run_ptr = self.online.expect("online state required");
        let t_ptr = table.as_ptr();
        // SAFETY: collects unsettled or settled dead rows for `input` under `pg_try`.
        unsafe {
            pg_try_void(move || {
                let run = &mut *run_ptr;
                let ins = &*run.job.ins.add(input);
                let rt = if !run.job.fold.is_null() {
                    sift_f2c_fold_row_tids_fn()
                } else {
                    None
                };
                if unsettled {
                    sift_compact_collect_unsettled_dead(
                        run.job.rel,
                        run.job.part_id,
                        &ins.d,
                        ins.ngranules,
                        ins.grows,
                        ins.dead.all.cast(),
                        t_ptr,
                        (&raw mut run.hc).cast(),
                        rt,
                        run.job.fold,
                        &mut run.unsettled,
                    );
                } else {
                    sift_compact_collect_settled_dead(
                        run.job.rel,
                        run.job.part_id,
                        &ins.d,
                        ins.ngranules,
                        ins.grows,
                        t_ptr,
                        rt,
                        run.job.fold,
                        &mut run.delta,
                    );
                }
            })
        }
    }
}

impl OnlineHost for PgCompact<'_> {
    fn prepare_online(&mut self) -> Result<OnlinePlan, SiftError> {
        let run_ptr = self.online.expect("online state required");
        // SAFETY: mirrors `prepare_online` in `compact.c`.
        unsafe {
            sift_f2c_compact_visit(37);
            let packed = pg_try(move || {
                let run = &mut *run_ptr;
                let s = &mut run.job;
                let rel = s.rel;
                let part_id = s.part_id;
                run.need_bridge |= sift_f2s_bridge_needed(rel);
                run.need_lineage = run.need_bridge || sift_transform_needed(rel);
                sift_f2c_edit_init_online(
                    run.edit.as_mut_ptr().cast(),
                    part_id,
                    run.key_lo,
                    run.gens,
                    s.ngens,
                    sift_f2_spec_key_sig(s.spec.cast()),
                );
                run.rel_ext = pg_alloc(ptr::null_mut(), size_of::<CExtent>(), false).cast();
                sift_xid_horizon_init(&mut run.hc, CFullTransactionId { value: run.horizon });
                sift_fsm_meta_pool_drain(rel);
                sift_col_meta_maybe_upgrade_24(rel);
                if !sift_manifest_find_entry(rel, part_id, run.key_lo, &mut run.entry) {
                    return 2u8;
                }
                s.bounds_hold = (run.entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0
                    || sift_epoch_bounds_hold(
                        s.cut.cast(),
                        sift_f2c_col_delta_anchor_flags(rel, &run.entry),
                    );
                let mut nparts: c_int = 0;
                let parts = sift_manifest_read_parts(rel, &run.entry, &mut nparts);
                s.ins = sift_compact_read_inputs(
                    rel.cast(),
                    part_id,
                    parts.cast(),
                    nparts,
                    run.gens,
                    s.ngens,
                    (&raw mut run.hc).cast(),
                    ptr::null_mut(),
                )
                .cast();
                let mut any_unsettled = false;
                for i in 0..s.ngens.max(0) as usize {
                    any_unsettled |= (*s.ins.add(i)).dead.unsettled;
                }
                run.draft.inline_ok = run.need_lineage
                    && !any_unsettled
                    && sift_transform_inline_ok(
                        rel,
                        run.need_bridge,
                        (&raw const (*s.ins).d).cast(),
                        size_of::<CSiftCompactIn>(),
                        s.ngens,
                    );
                let packed = sift_compact_any_packed_slot(s.ins.cast(), s.ngens);
                if packed {
                    sift_manifest_require_owners(rel);
                }
                s.fold = sift_f2c_fold_open(
                    rel,
                    &run.entry,
                    parts,
                    nparts,
                    run.gens,
                    s.ngens,
                    run.horizon,
                );
                s.slack = sift_compact_preagg_slack(parts.cast(), nparts, run.gens, s.ngens);
                pg_free(parts.cast());
                let dv = sift_derived_list_prepare(rel);
                ptr::copy_nonoverlapping(
                    (&raw const dv).cast::<u8>(),
                    run.derived.as_mut_ptr(),
                    280,
                );
                run.fold_buf.cx = sift_f2d_current_mcxt();
                s.hc = (&raw mut run.hc).cast();
                s.derived = run.derived.as_mut_ptr().cast();
                s.fold_buf = if run.need_bridge {
                    &raw mut run.fold_buf
                } else {
                    ptr::null_mut()
                };
                s.draft = if run.need_lineage {
                    &raw mut run.draft
                } else {
                    ptr::null_mut()
                };
                u8::from(packed)
            })?;
            if packed == 2 {
                return Err(SiftError::InvalidParam {
                    msg: format!(
                        "sift: partition {} is not in the manifest",
                        self.job.part_id
                    ),
                });
            }
            let unsettled: Vec<bool> = (0..self.ninputs)
                .map(|i| (*self.job.ins.add(i)).dead.unsettled)
                .collect();
            Ok(OnlinePlan {
                unsettled,
                packed: packed != 0,
                ..self.asked.clone()
            })
        }
    }

    fn outputs(&self) -> usize {
        // SAFETY: reads output count.
        unsafe { (*self.job.nout).max(0) as usize }
    }

    fn prepare_fold(&mut self) -> Result<(), SiftError> {
        let run_ptr = self.online.expect("online state required");
        // SAFETY: ends derived view and prepares fold state under `pg_try`.
        unsafe {
            pg_try_void(move || {
                let run = &mut *run_ptr;
                sift_derived_list_view_end(run.derived.as_mut_ptr().cast());
                if !run.job.fold.is_null() {
                    sift_f2c_fold_prepare(
                        run.job.fold,
                        run.job.part_id,
                        run.key_lo,
                        run.out,
                        run.nout,
                    );
                }
            })
        }
    }

    fn collect_unsettled(&mut self, input: usize, settled: &SettledRows) -> Result<(), SiftError> {
        self.collect_dead_rows(input, settled, true)
    }

    fn collect_settled(&mut self, input: usize, settled: &SettledRows) -> Result<(), SiftError> {
        self.collect_dead_rows(input, settled, false)
    }

    fn adopt(&mut self, deletes: Deletes) -> Result<bool, SiftError> {
        let run_ptr = self.online.expect("online state required");
        let is_unsettled = deletes == Deletes::Unsettled;
        // SAFETY: adopts collected deletes into outputs.
        unsafe {
            pg_try(move || {
                let run = &mut *run_ptr;
                let del: *mut CSiftCompactDeletes = if is_unsettled {
                    &raw mut run.unsettled
                } else {
                    &raw mut run.delta
                };
                let ok = (*del).n == 0
                    || sift_compact_adopt_deletes(
                        run.job.rel,
                        run.job.part_id,
                        del,
                        run.out,
                        run.nout,
                    );
                if is_unsettled && !(*del).recs.is_null() {
                    pg_free((*del).recs.cast());
                }
                ok
            })
        }
    }

    fn test_gates(&mut self) -> Result<(), SiftError> {
        #[cfg(feature = "testing")]
        let run_ptr = self.online.expect("online state required");
        // SAFETY: fires compaction gates and testing meanwhile-delete injection.
        unsafe {
            pg_try_void(move || {
                super::f2cv_op::sift_f2c_gate_compact();
                #[cfg(feature = "testing")]
                if sift_f2c_test_compact_delete_pending() {
                    let run = &mut *run_ptr;
                    crate::f2::storage::compact::exec_core::adopt_api::sift_compact_test_delete_meanwhile(
                        run.job.rel,
                        run.job.part_id,
                        run.key_lo,
                        &(*run.job.ins).d,
                        run.job.spec,
                    );
                }
                super::f2cv_op::sift_f2c_gate_release();
            })
        }
    }

    fn wants_lineage(&mut self, did_join: bool, any_unsettled: bool) -> Result<bool, SiftError> {
        let run = unsafe { &*self.online.expect("online state required") };
        Ok(run.need_lineage
            && !run.draft.embedded
            && (run.need_bridge || run.draft.populated || did_join || any_unsettled))
    }

    fn lock_split(&mut self) -> Result<bool, SiftError> {
        let run_ptr = self.online.expect("online state required");
        // SAFETY: conditional exclusive lock on split lock page.
        unsafe {
            pg_try(move || {
                let run = &mut *run_ptr;
                run.split_locked = sift_f2c_page_lock(run.job.rel, SIFT_F2_SPLIT_LOCK_BLKNO, true);
                run.split_locked
            })
        }
    }

    fn lock_lineage(&mut self) -> Result<bool, SiftError> {
        let run_ptr = self.online.expect("online state required");
        // SAFETY: acquires lineage lock page (nowait in background maintenance).
        unsafe {
            pg_try(move || {
                let run = &mut *run_ptr;
                let bg = sift_maint_step_active();
                run.lineage_locked =
                    sift_f2c_page_lock(run.job.rel, SIFT_F2_LINEAGE_LOCK_BLKNO, bg);
                run.lineage_locked
            })
        }
    }

    fn lock_partition(&mut self) -> Result<bool, SiftError> {
        let run_ptr = self.online.expect("online state required");
        // SAFETY: acquires `SIFT_PART_CHANGE` lock.
        unsafe {
            pg_try(move || {
                let run = &mut *run_ptr;
                let bg = sift_maint_step_active();
                run.part_locked = sift_part_lock_acquire(
                    run.job.rel,
                    run.job.part_id as u32,
                    SIFT_PART_CHANGE,
                    PG_EXCLUSIVE_LOCK,
                    bg,
                );
                run.part_locked
            })
        }
    }

    fn begin_commit(&mut self) -> Result<(), SiftError> {
        let run_ptr = self.online.expect("online state required");
        // SAFETY: begins dep hint and acquires parallel commit lock if needed.
        unsafe {
            pg_try_void(move || {
                let run = &mut *run_ptr;
                if run.lineage_locked {
                    sift_transform_dep_hint_begin(run.job.rel);
                    run.dep_hint = true;
                }
                if run.split_locked || run.lineage_locked {
                    run.commit_holdoff = sift_f2c_holdoff_count();
                    run.commit_locked = sift_maint_par_commit_lock();
                }
            })
        }
    }

    fn reread_parts(&mut self) -> Result<bool, SiftError> {
        let run_ptr = self.online.expect("online state required");
        // SAFETY: re-reads partition parts under lock and builds `by_gen` index.
        unsafe {
            pg_try(move || {
                let run = &mut *run_ptr;
                run.parts = if sift_manifest_find_entry(
                    run.job.rel,
                    run.job.part_id,
                    run.key_lo,
                    &mut run.entry,
                ) {
                    sift_manifest_read_parts(run.job.rel, &run.entry, &mut run.nparts)
                } else {
                    ptr::null_mut()
                };
                !run.parts.is_null()
            })
        }
    }

    fn recheck_input(&mut self, input: usize) -> Result<bool, SiftError> {
        let run_ptr = self.online.expect("online state required");
        // SAFETY: checks whether input `input` stayed at same block and collects meanwhile DVs.
        unsafe {
            pg_try(move || {
                let run = &mut *run_ptr;
                let s = &mut run.job;
                let ins = &mut *s.ins.add(input);
                let target_gen = *run.gens.add(input);
                let mut now_d: *const CSiftPartDesc = ptr::null();
                for j in 0..run.nparts.max(0) as usize {
                    let cand = run.parts.add(j);
                    if (*cand).part_gen == target_gen {
                        now_d = cand;
                        break;
                    }
                }
                if now_d.is_null() || (*now_d).header_blk != ins.d.header_blk {
                    return false;
                }
                if (*now_d).dv_gen != ins.d.dv_gen
                    || (*now_d).dv_blk != ins.d.dv_blk
                    || ((*now_d).dv_blk != INVALID_BLOCK_NUMBER
                        && sift_dv_stream_len(s.rel, (*now_d).dv_blk) != ins.dead.stream_len)
                {
                    let caller = sift_f2d_current_mcxt();
                    let vcx = sift_mem_allocset_create(caller, c"sift compact vector".as_ptr());
                    let keep = sift_f2d_mcxt_switch(vcx);
                    let now = sift_dv_read(s.rel, now_d.cast(), s.part_id as u32, ins.grows);
                    sift_f2d_mcxt_switch(keep);
                    sift_compact_collect_meanwhile(
                        s.rel,
                        s.part_id as u32,
                        &ins.d,
                        ins.dead.committed.cast(),
                        now.cast(),
                        s.fold,
                        &mut run.delta,
                    );
                    sift_f2d_mcxt_delete(vcx);
                }
                ins.d = *now_d;
                true
            })
        }
    }

    fn promote_and_release(&mut self) -> Result<(), SiftError> {
        let run_ptr = self.online.expect("online state required");
        // SAFETY: frees `by_gen`, updates `promoted`, pushes input DV extents.
        unsafe {
            pg_try_void(move || {
                let run = &mut *run_ptr;
                (*run.job.res).promoted = run.nout > 0;
                for ins in
                    sift_pg_base::guard::opt_slice(run.job.ins, run.job.ngens.max(0) as usize)
                {
                    (*run.job.res).promoted =
                        (*run.job.res).promoted && (*run.out).level > ins.d.level;
                    sift_dv_extents_push(
                        run.job.rel,
                        (&raw const ins.d).cast(),
                        &mut run.rel_ext,
                        &mut run.nrel,
                    );
                }
            })
        }
    }

    fn commit_fold(&mut self) -> Result<bool, SiftError> {
        let run_ptr = self.online.expect("online state required");
        // SAFETY: commits fold state if active.
        unsafe {
            pg_try(move || {
                let run = &mut *run_ptr;
                run.job.fold.is_null()
                    || sift_f2c_fold_commit(
                        run.job.fold,
                        &run.entry,
                        run.parts,
                        run.nparts,
                        run.out,
                        run.nout,
                        run.edit.as_mut_ptr().cast(),
                        &mut run.rel_ext,
                        &mut run.nrel,
                        &mut (*run.job.res).stripped,
                    )
            })
        }
    }

    fn publish(&mut self, lineage: bool, granules_preserved: bool) -> Result<(), SiftError> {
        let run_ptr = self.online.expect("online state required");
        // SAFETY: populates manifest edit, attaches lineage/bridge, commits manifest & xform.
        unsafe {
            pg_try_void(move || {
                let run = &mut *run_ptr;
                let s = &mut run.job;
                sift_f2c_edit_set_publish(
                    run.edit.as_mut_ptr().cast(),
                    run.out,
                    run.nout,
                    run.rel_ext,
                    run.nrel,
                    &mut run.committed,
                );
                (*s.res).nparts_out = run.nout;
                let _ = sift_wal_snapshot_conflict(s.rel, INVALID_BLOCK_NUMBER, (*s.res).stripped);
                if lineage {
                    sift_f2s_lineage_attach_run(
                        s.rel,
                        s.part_id,
                        &mut run.draft,
                        (&raw const (*s.ins).d).cast(),
                        size_of::<CSiftCompactIn>(),
                        s.ngens,
                        run.out,
                        run.nout,
                        granules_preserved,
                        (*s.res).dead_dropped,
                        (*s.res).aborted_dropped,
                        s.did_fold,
                        if run.need_bridge {
                            &run.fold_buf
                        } else {
                            ptr::null()
                        },
                        run.lineage.as_mut_ptr().cast(),
                        run.edit.as_mut_ptr().cast(),
                        &mut run.rel_ext,
                        &mut run.nrel,
                    );
                    if run.need_bridge {
                        run.bridge_slot = sift_f2s_bridge_begin(
                            s.rel,
                            s.part_id,
                            (&raw const (*s.ins).d).cast(),
                            size_of::<CSiftCompactIn>(),
                            s.ngens,
                            run.out,
                            run.nout,
                        );
                    }
                }
                let _ = sift_manifest_commit(s.rel, run.edit.as_mut_ptr().cast());
                let xform_ptr = run.lineage.as_mut_ptr().add(8).cast();
                sift_transform_commit(s.rel, xform_ptr);
                super::f2cv_op::sift_f2c_gate_fold(!s.fold.is_null());
            })
        }
    }

    fn abandon(&mut self) -> Result<(), SiftError> {
        let run_ptr = self.online.expect("online state required");
        // SAFETY: aborts lineage, finishes fold uncommitted, releases output parts.
        unsafe {
            pg_try_void(move || {
                let run = &mut *run_ptr;
                let nout = run.nout;
                run.nout = 0;
                sift_f2s_lineage_abort(run.job.rel, run.lineage.as_mut_ptr().cast());
                if !run.job.fold.is_null() {
                    sift_f2c_fold_finish(run.job.fold, false, sift_f2c_holdoff_count());
                }
                sift_compact_release_outputs(
                    run.job.rel.cast(),
                    run.job.part_id,
                    run.out.cast(),
                    nout,
                );
            })
        }
    }
}
