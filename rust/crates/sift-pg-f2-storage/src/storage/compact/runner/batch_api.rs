pub(crate) use crate::c::sift_host_pin_heap;
use crate::f2::storage::abi::base::{
    sift_f2d_current_mcxt, sift_f2d_mcxt_delete, sift_f2d_mcxt_reset, sift_f2d_repalloc_huge,
};
use crate::f2::storage::abi::structs::{CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::runner::part_io::{
    sift_compact_release_outputs_dv, sift_compact_release_outputs_quiet,
};
use crate::f2::storage::compact::xform::batch::sift_transform_draft_free;
use crate::f2::storage::compact::xform::draft::CSiftTransformDraft;
use crate::f2::storage::root::entry::sift_f2_spec_key_sig;
use crate::host::CSiftLineageFoldBuf;
use crate::manifest::batch::{ManifestBatchHandle, batch_committed};
use crate::storage::compact::runner::compact_api::{compact_memory, sift_compact_batch_write};
use crate::storage::compact::runner::pg_try::{
    CSiftCompactBatch, CSiftCompactChunk, CSiftCompactIn, CommitLockGuard, DepHintGuard, McxtSwitchGuard,
    PageLockGuard, SIFT_BLCKSZ, SIFT_BUDGET_MAINT_MEM, SIFT_F2_LINEAGE_LOCK_BLKNO, SIFT_MAX_PART_LEVEL, pg_try,
    pg_try_void, run_pg_call, sift_f2c_compact_visit,
};
use crate::storage::compact::runner::rust_deps::{
    sift_col_meta_maybe_upgrade_24, sift_fsm_meta_pool_drain, sift_manifest_batch_begin, sift_manifest_batch_end,
    sift_manifest_batch_publish, sift_manifest_batch_put, sift_manifest_batch_retire,
    sift_manifest_batch_set_scope_ref,
};
use crate::storage::compact::runner::xform_lineage_api::{
    SiftTransformDraftCaptureGenericArgs, sift_transform_collect_inline_inputs, sift_transform_draft_add_folds,
    sift_transform_draft_capture_generic, sift_transform_draft_clone,
};
use crate::storage::compact::runner::xform_log_api::{
    sift_transform_abort, sift_transform_commit, sift_transform_dep_hint_begin, sift_transform_prepare_batch,
};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PART_FLAG_UNFROZEN;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_base::pg::{LockMode, PartLock, xact};
#[inline]
pub unsafe fn sift_derived_list_view_end(view: &mut crate::storage::lookup::route::CDerivedListBuildView) {
    unsafe { (crate::host::bindings().preagg.sift_derived_list_view_end)(ptr::from_mut(view).cast()) };
}
use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2c_bridge_slot_push, sift_f2c_bridge_slots_finish, sift_f2c_compact_note,
};
use sift_pg_core::sys::runtime::spool::{
    sift_spool_budget, sift_spool_close, sift_spool_len, sift_spool_read, sift_spool_rewind, sift_spool_write,
};
fn batch_output_budget(entry: Option<&CSiftPartitionEntry>) -> usize {
    let est_parts = entry.map_or(0, |e| (e.nparts as usize).max((e.total_bytes as usize) / SIFT_BLCKSZ as usize));
    let maint_budget = (crate::host::bindings().crt.sift_mem_budget_bytes)(SIFT_BUDGET_MAINT_MEM, 1, 1);
    est_parts.saturating_mul(size_of::<CSiftPartDesc>()).min(maint_budget)
}
pub unsafe fn sift_compact_batch_begin(b: &mut CSiftCompactBatch, version: u64) {
    unsafe {
        let br = &mut *b;
        sift_host_pin_heap();
        sift_fsm_meta_pool_drain(&*br.rel);
        sift_col_meta_maybe_upgrade_24(br.rel.as_ref());
        let ksig = sift_f2_spec_key_sig(br.spec);
        br.list = sift_manifest_batch_begin(&*br.rel, &*br.entry.cast(), version, ksig).as_ptr().cast();
        br.outputs = sift_spool_budget(batch_output_budget(br.entry.as_ref())).cast();
        br.xform_cx =
            sift_mem_allocset_create(sift_pg_base::pg::context(sift_f2d_current_mcxt()), c"sift compact xform")
                .as_ptr();
    }
}
unsafe fn batch_push_xform(br: &mut CSiftCompactBatch, dr: CSiftTransformDraft) {
    unsafe {
        sift_f2c_compact_visit(30);
        if br.nxforms == br.xforms_cap {
            br.xforms_cap = (br.xforms_cap * 2).max(8);
            let bytes = (br.xforms_cap as usize) * size_of::<CSiftTransformDraft>();
            br.xforms = match sift_pg_base::pg::PgSlice::from_raw(ptr::slice_from_raw_parts_mut(
                br.xforms.cast(),
                br.nxforms as usize * size_of::<CSiftTransformDraft>(),
            )) {
                None => callback_result(alloc_typed::<u8>(bytes, true)).cast(),
                Some(previous) => sift_f2d_repalloc_huge(previous, bytes)
                    .map_or_else(|e| crate::storage::common::raise_sift_err(e), |buf| buf.into_raw().cast()),
            };
        }
        *br.xforms.add(br.nxforms as usize) = dr;
        br.nxforms += 1;
    }
}

pub unsafe fn sift_compact_batch_record_xform(
    br: &mut CSiftCompactBatch,
    draft: &mut CSiftTransformDraft,
    inputs: &[CSiftCompactIn],
    outputs: &[CSiftPartDesc],
    pure_granule_order: bool,
    dead_dropped: u64,
    aborted_dropped: u64,
    fold_buf: Option<&CSiftLineageFoldBuf>,
) {
    unsafe {
        sift_f2c_compact_visit(31);
        let part_id = (*br.entry).part_id;
        if (crate::host::bindings().scope.sift_f2s_bridge_needed)(br.rel) {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(br.xform_cx);
            let slot = (crate::host::bindings().scope.sift_f2s_bridge_begin)(
                br.rel,
                part_id,
                inputs.as_ptr().cast(),
                size_of::<CSiftCompactIn>(),
                inputs.len() as c_int,
                outputs.as_ptr().cast(),
                outputs.len() as c_int,
            );
            br.bridge_slots = sift_f2c_bridge_slot_push(br.bridge_slots.cast(), slot).cast();
            drop(_mcxt);
        }
        if draft.populated {
            draft.part_id = part_id;
            sift_transform_draft_add_folds(draft, fold_buf);
        } else {
            sift_transform_draft_capture_generic(SiftTransformDraftCaptureGenericArgs {
                d: draft,
                rel: &*br.rel,
                part_id,
                inputs: inputs.iter().map(|i| &i.d),
                outputs,
                pure_granule_order,
                dead_dropped,
                aborted_dropped,
                folded_deltas: false,
                fold_buf,
            });
        }
        if !draft.populated {
            return;
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(br.xform_cx);
        for promoted in sift_transform_collect_inline_inputs(&*br.rel, inputs.iter().map(|i| &i.d)) {
            batch_push_xform(br, promoted);
        }
        let cloned = sift_transform_draft_clone(draft);
        batch_push_xform(br, cloned);
        drop(_mcxt);
        sift_transform_draft_free(draft);
    }
}
unsafe fn stage_outputs(br: &mut CSiftCompactBatch, rr: &mut CSiftCompactChunk, res: &mut CSiftCompactResult) {
    unsafe {
        sift_f2c_compact_visit(32);
        res.nparts_out = rr.out.len() as c_int;
        for d in &mut rr.out {
            sift_manifest_batch_put(&mut *br.list.cast(), &*ptr::from_ref(d).cast());
            br.plan_rewrites |= d.level == SIFT_MAX_PART_LEVEL as u8 || (d.flags & SIFT_PART_FLAG_UNFROZEN as u16) != 0;
            sift_spool_write(br.outputs.cast(), ptr::from_ref(d).cast(), size_of::<CSiftPartDesc>());
            d.header_blk = INVALID_BLOCK_NUMBER;
        }
        rr.out.clear();
        br.stripped = br.stripped.max(res.stripped);
        br.changed = true;
    }
}
struct StageCleanupGuard<'a> {
    rel: &'a HostRel,
    id: u64,
    mcxt: Option<sift_pg_base::pg::PgMcxtGuard>,
    run: &'a mut CSiftCompactChunk,
    mem: &'a mut CMemTracker,
}
impl Drop for StageCleanupGuard<'_> {
    fn drop(&mut self) {
        self.mcxt.take();
        unsafe {
            sift_derived_list_view_end(&mut self.run.derived);
            let held = xact::hold_interrupts();
            sift_compact_release_outputs_quiet(self.rel, self.id, &mut self.run.out);
            drop(held);
            (crate::host::bindings().crt.sift_mem_end)(self.mem);
        }
    }
}
pub unsafe fn sift_compact_batch_stage_try(
    b: &mut CSiftCompactBatch,
    source: &sift_abi::handles::SiftSpool,
    n: c_int,
) -> Result<u64, sift_host::SiftError> {
    unsafe {
        let rel = b.rel;
        sift_f2c_compact_visit(33);
        let id = (*b.entry).part_id;
        let old = sift_pg_base::pg::context(sift_f2d_current_mcxt());
        let mut mem = pg_try(|| compact_memory(old, 1))?;
        let mut res: CSiftCompactResult = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut run = CSiftCompactChunk { out: Vec::new(), derived: sift_pg_base::zero::FromZeros::new_zeroed() };
        let done = {
            let cleanup = StageCleanupGuard {
                rel: &*rel,
                id,
                mcxt: Some(sift_pg_base::pg::PgMcxtGuard::switch(mem.root_cx)),
                run: &mut run,
                mem: &mut mem,
            };
            pg_try(|| {
                let ok = sift_compact_batch_write(b, source, n, cleanup.mem, cleanup.run, &mut res);
                if ok {
                    stage_outputs(b, cleanup.run, &mut res);
                }
                let _ = (crate::host::bindings().crt.sift_mem_used)(cleanup.mem);
                ok
            })?
        };
        sift_f2c_compact_note(&res, false, done);
        Ok(if done { res.bytes_out } else { 0 })
    }
}
pub unsafe fn sift_compact_batch_publish_try(b: &mut CSiftCompactBatch) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let rel = b.rel;
        let br = &mut *b;
        if !br.changed {
            return Ok(false);
        }
        let bg = (crate::host::bindings().maint.sift_maint_step_active)();
        let stripped = br.stripped;
        pg_try_void(move || {
            crate::storage::compact::runner::f2cv_op::sift_f2c_gate_compact();
            crate::storage::compact::runner::f2cv_op::sift_f2c_gate_release();
            let _ = (crate::host::bindings().crt.sift_wal_snapshot_conflict)(rel, INVALID_BLOCK_NUMBER, stripped);
        })?;
        let _lineage_lock = if br.nxforms > 0 {
            let Some(lg) = PageLockGuard::acquire(&*rel, SIFT_F2_LINEAGE_LOCK_BLKNO, bg)? else {
                return Ok(false);
            };
            Some(lg)
        } else {
            None
        };
        let part_id = (*br.entry).part_id;
        let _part_lock = if bg {
            let Some(held) = PartLock::Change.of(&*rel, part_id).try_hold(LockMode::EXCLUSIVE)? else {
                return Ok(false);
            };
            Some(held)
        } else {
            None
        };
        let _dep_hint = if _lineage_lock.is_some() {
            pg_try_void(move || sift_transform_dep_hint_begin(&*rel))?;
            Some(DepHintGuard)
        } else {
            None
        };
        let _commit_lock = if _lineage_lock.is_some() { CommitLockGuard::acquire() } else { None };
        let ok = pg_try(move || {
            let br2 = &mut *b;
            if br2.nxforms > 0 {
                br2.xform_prep = sift_transform_prepare_batch(
                    &*br2.rel,
                    sift_pg_base::guard::opt_slice(br2.xforms, br2.nxforms as usize),
                );
                if br2.xform_prep.active {
                    if br2.xform_prep.nold_ext > 0 {
                        sift_manifest_batch_retire(
                            &mut *br2.list.cast(),
                            sift_pg_base::guard::opt_slice(br2.xform_prep.old_ext, br2.xform_prep.nold_ext as usize),
                        );
                    }
                    sift_manifest_batch_set_scope_ref(
                        &mut *br2.list.cast(),
                        &*ptr::from_ref(&br2.xform_prep.sref).cast(),
                    );
                }
            }
            sift_manifest_batch_publish(&mut *br2.list.cast())
        })?;
        drop(_commit_lock);
        drop(_dep_hint);
        drop(_part_lock);
        drop(_lineage_lock);
        if !ok {
            return Ok(false);
        }
        pg_try_void(move || (crate::host::bindings().preagg.sift_derived_request_for_base)(rel.cast()))?;
        Ok(true)
    }
}
pub unsafe fn sift_compact_batch_end(b: &mut CSiftCompactBatch) {
    unsafe {
        let rel = b.rel;
        run_pg_call(rel.as_ref(), || {
            sift_f2c_compact_visit(34);
            let br = &mut *b;
            let slots = br.bridge_slots;
            let committed = batch_committed(br.list.cast::<ManifestBatchHandle>().as_ref());
            br.committed = committed;
            pg_try_void(move || sift_f2c_bridge_slots_finish(slots.cast(), committed))?;
            if !committed {
                let caller = sift_f2d_current_mcxt();
                let cx = pg_try(move || {
                    sift_mem_allocset_create(sift_pg_base::pg::context(caller), c"sift vacuum abandon").as_ptr()
                })?;
                let _cx_owned = sift_pg_base::pg::PgMemCtx::from_owned(cx);
                let _sw = McxtSwitchGuard::switch(cx);
                let part_id = (*br.entry).part_id;
                let outputs = br.outputs;
                let prep_ptr = &raw mut br.xform_prep;
                pg_try_void(move || {
                    sift_transform_abort(&*rel, &mut *prep_ptr);
                    sift_spool_rewind(outputs.cast());
                    let total = sift_spool_len(outputs.cast());
                    let step = size_of::<CSiftPartDesc>();
                    for _ in (0..total).step_by(step) {
                        let mut d: CSiftPartDesc = sift_pg_base::zero::FromZeros::new_zeroed();
                        sift_spool_read(outputs.cast(), (&raw mut d).cast(), size_of::<CSiftPartDesc>());
                        if d.header_blk == INVALID_BLOCK_NUMBER {
                            sift_compact_release_outputs_dv(&*rel, &d);
                        } else {
                            sift_compact_release_outputs_quiet(&*rel, part_id, core::slice::from_mut(&mut d));
                        }
                        sift_f2d_mcxt_reset(cx);
                    }
                })?;
            } else {
                let prep_ptr = &raw mut br.xform_prep;
                pg_try_void(move || sift_transform_commit(&*rel, &mut *prep_ptr))?;
            }
            if !br.xform_cx.is_null() {
                sift_f2d_mcxt_delete(br.xform_cx);
            }
            br.xform_cx = ptr::null_mut();
            br.xforms = ptr::null_mut();
            br.nxforms = 0;
            br.xforms_cap = 0;
            let outputs = br.outputs;
            let list = br.list;
            pg_try_void(move || {
                sift_spool_close(outputs.cast());
                if let Some(h) = sift_pg_base::pg::borrow::PgRef::from_raw(list.cast()) {
                    sift_manifest_batch_end(h);
                }
            })
        });
    }
}
pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;
