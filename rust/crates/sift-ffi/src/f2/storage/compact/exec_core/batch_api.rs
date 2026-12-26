//! Direct C-ABI entrypoints replacing `src/col/f2/compact/batch.c` (267 C LOC).

use crate::f2c_preagg_derived_ffi::pdl_pg::derived_am::sift_derived_request_for_base;
use crate::maint_pg_ffi::pacer::sift_maint_worker_budget_bytes;
use crate::maint_pg_ffi::runtime::sift_maint_step_active;
pub(crate) use crate::r3_core_ffi::crt::misc_host::sift_wal_snapshot_conflict;
pub(crate) use crate::r3_core_ffi::crt::runtime::sift_part_lock_acquire;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::format::SIFT_PART_FLAG_UNFROZEN;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use crate::f2b_scope_ffi::prebuilt_lineage_ffi::CSiftLineageFoldBuf;
use crate::f2d_storage_ffi::abi::{
    pg_alloc, pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_delete, sift_f2d_mcxt_reset,
    sift_f2d_mcxt_switch, sift_f2d_repalloc_huge,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartitionEntry};
use crate::f2d_storage_ffi::compact_core_ffi::ext::{
    sift_compact_release_outputs_dv, sift_compact_release_outputs_quiet,
};
use crate::f2d_storage_ffi::compact_exec_ffi::CSiftCompactResult;
use crate::f2d_storage_ffi::f2_root_ffi::sift_f2_spec_key_sig;
use crate::f2d_storage_ffi::xform_batch_ffi::sift_transform_draft_free;
use crate::f2d_storage_ffi::xform_draft_ffi::CSiftTransformDraft;
use crate::r3_core_ffi::memtrack::{
    CMemTracker, sift_mem_budget_bytes, sift_mem_end, sift_mem_init_sub, sift_mem_used,
};

use super::compact_api::sift_compact_batch_write;
use super::pg_try::{
    CSiftCompactBatch, CSiftCompactChunk, CommitLockGuard, DepHintGuard, McxtOwnedGuard,
    McxtSwitchGuard, PG_EXCLUSIVE_LOCK, PageLockGuard, PartLockGuard, SIFT_BLCKSZ,
    SIFT_BUDGET_MAINT_MEM, SIFT_F2_LINEAGE_LOCK_BLKNO, SIFT_MAX_PART_LEVEL, SIFT_PART_CHANGE,
    pg_try, pg_try_void, run_pg_call, run_pg_call_out, sift_f2c_compact_visit, sift_f2c_gate,
    sift_f2c_interrupts_hold,
};
use super::xform_lineage_api::{
    sift_transform_collect_inline_inputs, sift_transform_draft_add_folds,
    sift_transform_draft_capture_generic, sift_transform_draft_clone,
};
use super::xform_log_api::{
    sift_transform_abort, sift_transform_commit, sift_transform_dep_hint_begin,
    sift_transform_prepare_batch,
};

use super::rust_deps::{
    sift_col_meta_maybe_upgrade_24, sift_fsm_meta_pool_drain, sift_manifest_batch_begin,
    sift_manifest_batch_end, sift_manifest_batch_publish, sift_manifest_batch_put,
    sift_manifest_batch_retire, sift_manifest_batch_set_scope_ref,
};

unsafe extern "C" {
    pub(crate) fn sift_host_pin_heap();

}

#[inline]
unsafe fn sift_derived_list_view_end(view: *mut c_void) {
    unsafe { crate::f2::preagg::lookup_host_rs::sift_derived_list_view_end(view.cast()) };
}

#[inline]
unsafe fn sift_f2s_bridge_needed(rel: *mut c_void) -> bool {
    unsafe { crate::f2::scope::store::bridge_rt::sift_f2s_bridge_needed(rel) }
}

#[inline]
unsafe fn sift_f2s_bridge_begin(
    rel: *mut c_void,
    part_id: u64,
    inputs: *const c_char,
    stride: usize,
    nold: c_int,
    outputs: *const CSiftPartDesc,
    nnew: c_int,
) -> c_int {
    unsafe {
        crate::f2::scope::store::bridge_rt::sift_f2s_bridge_begin(
            rel,
            part_id,
            inputs.cast(),
            stride,
            nold,
            outputs.cast(),
            nnew,
        )
    }
}
use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::{
    sift_f2c_bridge_slot_push, sift_f2c_bridge_slots_finish, sift_f2c_compact_note,
};

use crate::core_runtime::spool_ffi::{
    sift_spool_budget, sift_spool_close, sift_spool_len, sift_spool_read, sift_spool_rewind,
    sift_spool_write,
};

fn batch_output_budget(entry: *const CSiftPartitionEntry) -> usize {
    let est_parts = if !entry.is_null() {
        // SAFETY: `entry` validated non-null.
        let e = unsafe { &*entry };
        (e.nparts as usize).max((e.total_bytes as usize) / SIFT_BLCKSZ)
    } else {
        0
    };
    let maint_budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
    est_parts
        .saturating_mul(size_of::<CSiftPartDesc>())
        .min(maint_budget)
}

/// # Safety
/// `b` must point to a valid `SiftCompactBatch`.
pub(crate) unsafe fn sift_compact_batch_begin(b: *mut CSiftCompactBatch, version: u64) {
    // SAFETY: zero live `Drop` locals across throwing PG/manifest calls.
    unsafe {
        let br = &mut *b;
        sift_host_pin_heap();
        sift_fsm_meta_pool_drain(br.rel);
        sift_col_meta_maybe_upgrade_24(br.rel);
        let ksig = sift_f2_spec_key_sig(br.spec.cast());
        br.list = sift_manifest_batch_begin(br.rel, br.entry, version, ksig);
        br.outputs = sift_spool_budget(batch_output_budget(br.entry));
        br.xform_cx =
            sift_mem_allocset_create(sift_f2d_current_mcxt(), c"sift compact xform".as_ptr());
    }
}

unsafe fn batch_push_xform(b: *mut CSiftCompactBatch, dr: CSiftTransformDraft) {
    // SAFETY: grows `b->xforms` inside `b->xform_cx` (already active).
    unsafe {
        sift_f2c_compact_visit(30);
        let br = &mut *b;
        if br.nxforms == br.xforms_cap {
            br.xforms_cap = (br.xforms_cap * 2).max(8);
            let bytes = (br.xforms_cap as usize) * size_of::<CSiftTransformDraft>();
            br.xforms = if br.xforms.is_null() {
                pg_alloc(ptr::null_mut(), bytes, true).cast()
            } else {
                let mut eb = sift_abi::SiftErrBuf::default();
                let p = sift_f2d_repalloc_huge(br.xforms.cast(), bytes, &mut eb);
                p.cast()
            };
        }
        *br.xforms.add(br.nxforms as usize) = dr;
        br.nxforms += 1;
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_batch_record_xform`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_compact_batch_record_xform(
    b: *mut CSiftCompactBatch,
    draft: *mut CSiftTransformDraft,
    inputs: *const c_char,
    stride: usize,
    nold: c_int,
    outputs: *const CSiftPartDesc,
    nnew: c_int,
    pure_granule_order: bool,
    dead_dropped: u64,
    aborted_dropped: u64,
    fold_buf: *const CSiftLineageFoldBuf,
) {
    // SAFETY: zero live `Drop` locals across PG/Rust calls.
    unsafe {
        sift_f2c_compact_visit(31);
        if b.is_null() || draft.is_null() {
            return;
        }
        let br = &mut *b;
        let part_id = (*br.entry).part_id;
        if sift_f2s_bridge_needed(br.rel) {
            let old = sift_f2d_mcxt_switch(br.xform_cx);
            let slot = sift_f2s_bridge_begin(br.rel, part_id, inputs, stride, nold, outputs, nnew);
            br.bridge_slots = sift_f2c_bridge_slot_push(br.bridge_slots, slot);
            sift_f2d_mcxt_switch(old);
        }
        if (*draft).populated {
            (*draft).part_id = part_id;
            sift_transform_draft_add_folds(draft, fold_buf);
        } else {
            sift_transform_draft_capture_generic(
                draft,
                br.rel,
                part_id,
                inputs,
                stride,
                nold,
                outputs,
                nnew,
                pure_granule_order,
                dead_dropped,
                aborted_dropped,
                false,
                fold_buf,
            );
        }
        if !(*draft).populated {
            return;
        }
        let old = sift_f2d_mcxt_switch(br.xform_cx);
        let mut promoted: *mut CSiftTransformDraft = ptr::null_mut();
        let nprom =
            sift_transform_collect_inline_inputs(br.rel, inputs, stride, nold, &mut promoted);
        for i in 0..nprom.max(0) as usize {
            batch_push_xform(b, *promoted.add(i));
        }
        if !promoted.is_null() {
            pg_free(promoted.cast());
        }
        let cloned = sift_transform_draft_clone(draft);
        batch_push_xform(b, cloned);
        sift_f2d_mcxt_switch(old);
        sift_transform_draft_free(draft);
    }
}

unsafe fn stage_outputs(
    b: *mut CSiftCompactBatch,
    run: *mut CSiftCompactChunk,
    res: *mut CSiftCompactResult,
) {
    // SAFETY: copies staged output descriptors into manifest batch & spool.
    unsafe {
        sift_f2c_compact_visit(32);
        let br = &mut *b;
        let rr = &mut *run;
        (*res).nparts_out = rr.nout;
        for i in 0..rr.nout.max(0) as usize {
            let d = &mut *rr.out.add(i);
            sift_manifest_batch_put(br.list, d);
            br.plan_rewrites |=
                d.level == SIFT_MAX_PART_LEVEL || (d.flags & SIFT_PART_FLAG_UNFROZEN as u16) != 0;
            sift_spool_write(
                br.outputs,
                ptr::from_ref(d).cast(),
                size_of::<CSiftPartDesc>(),
            );
            d.header_blk = INVALID_BLOCK_NUMBER;
        }
        rr.nout = 0;
        br.stripped = br.stripped.max((*res).stripped);
        br.changed = true;
    }
}

struct StageCleanupGuard {
    rel: *mut c_void,
    id: u64,
    old_cx: *mut HostMemCtx,
    run: *mut CSiftCompactChunk,
    mem: *mut CMemTracker,
}

impl Drop for StageCleanupGuard {
    fn drop(&mut self) {
        // SAFETY: mirrors `PG_FINALLY` in `sift_compact_batch_stage`.
        unsafe {
            sift_f2d_mcxt_switch(self.old_cx);
            sift_derived_list_view_end((*self.run).derived.as_mut_ptr().cast());
            sift_f2c_interrupts_hold(true);
            sift_compact_release_outputs_quiet(
                self.rel,
                self.id,
                (*self.run).out.cast(),
                (*self.run).nout,
            );
            sift_f2c_interrupts_hold(false);
            sift_mem_end(self.mem);
        }
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_batch_stage`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_batch_stage(
    b: *mut CSiftCompactBatch,
    source: *mut c_void,
    n: c_int,
) -> u64 {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        let rel = (*b).rel;
        run_pg_call_out(rel, 0u64, || {
            sift_f2c_compact_visit(33);
            let id = (*(*b).entry).part_id;
            let old = sift_f2d_current_mcxt();
            let mut mem: CMemTracker = zeroed();
            let mut res: CSiftCompactResult = zeroed();
            let mem_ptr = &raw mut mem;
            let (run_cx, run) = pg_try(move || {
                let cx = sift_mem_allocset_exact_create(old, c"f2_compact".as_ptr());
                sift_mem_init_sub(
                    mem_ptr,
                    c"f2_compact".as_ptr(),
                    cx.cast(),
                    true,
                    sift_maint_worker_budget_bytes(2, 1),
                );
                sift_f2d_mcxt_switch(cx);
                let r = pg_alloc(ptr::null_mut(), size_of::<CSiftCompactChunk>(), true)
                    .cast::<CSiftCompactChunk>();
                (cx, r)
            })?;
            let _ = run_cx;
            let done = {
                let _cleanup = StageCleanupGuard {
                    rel,
                    id,
                    old_cx: old,
                    run,
                    mem: mem_ptr,
                };
                let res_ptr = &raw mut res;
                pg_try(move || {
                    let ok = sift_compact_batch_write(b, source, n, mem_ptr, run, res_ptr);
                    if ok {
                        stage_outputs(b, run, res_ptr);
                    }
                    let _ = sift_mem_used(mem_ptr);
                    ok
                })?
            };
            sift_f2c_compact_note(&res, false, done);
            Ok(if done { res.bytes_out } else { 0 })
        })
    }
}

/// # Safety
/// `b` must point to a valid `SiftCompactBatch`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_batch_publish(b: *mut CSiftCompactBatch) -> bool {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        let rel = (*b).rel;
        run_pg_call_out(rel, false, || {
            let br = &mut *b;
            if !br.changed {
                return Ok(false);
            }
            let bg = sift_maint_step_active();
            let stripped = br.stripped;
            pg_try_void(move || {
                sift_f2c_gate(0, rel, false);
                sift_f2c_gate(1, rel, false);
                let _ = sift_wal_snapshot_conflict(rel, INVALID_BLOCK_NUMBER, stripped);
            })?;
            let _lineage_lock = if br.nxforms > 0 {
                let Some(lg) = PageLockGuard::acquire(rel, SIFT_F2_LINEAGE_LOCK_BLKNO, bg)? else {
                    return Ok(false);
                };
                Some(lg)
            } else {
                None
            };
            let part_id = (*br.entry).part_id;
            let _part_lock = if bg {
                let got = pg_try(move || {
                    sift_part_lock_acquire(
                        rel,
                        part_id as u32,
                        SIFT_PART_CHANGE,
                        PG_EXCLUSIVE_LOCK,
                        true,
                    )
                })?;
                if !got {
                    return Ok(false);
                }
                Some(PartLockGuard::adopt(rel, part_id, SIFT_PART_CHANGE))
            } else {
                None
            };
            let _dep_hint = if _lineage_lock.is_some() {
                pg_try_void(move || sift_transform_dep_hint_begin(rel))?;
                Some(DepHintGuard)
            } else {
                None
            };
            let _commit_lock = if _lineage_lock.is_some() {
                CommitLockGuard::acquire()
            } else {
                None
            };
            let ok = pg_try(move || {
                let br2 = &mut *b;
                if br2.nxforms > 0 {
                    br2.xform_prep = sift_transform_prepare_batch(br2.rel, br2.xforms, br2.nxforms);
                    if br2.xform_prep.active {
                        if br2.xform_prep.nold_ext > 0 {
                            sift_manifest_batch_retire(
                                br2.list,
                                br2.xform_prep.old_ext,
                                br2.xform_prep.nold_ext,
                            );
                        }
                        sift_manifest_batch_set_scope_ref(br2.list, &br2.xform_prep.sref);
                    }
                }
                sift_manifest_batch_publish(br2.list, &mut br2.committed)
            })?;
            drop(_commit_lock);
            drop(_dep_hint);
            drop(_part_lock);
            drop(_lineage_lock);
            if !ok {
                return Ok(false);
            }
            pg_try_void(move || sift_derived_request_for_base(rel))?;
            Ok(true)
        })
    }
}

/// # Safety
/// `b` must point to a valid `SiftCompactBatch`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_batch_end(b: *mut CSiftCompactBatch) {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        let rel = (*b).rel;
        run_pg_call(rel, || {
            sift_f2c_compact_visit(34);
            let br = &mut *b;
            let slots = br.bridge_slots;
            let committed = br.committed;
            pg_try_void(move || sift_f2c_bridge_slots_finish(slots, committed))?;
            if !br.committed {
                let caller = sift_f2d_current_mcxt();
                let cx = pg_try(move || {
                    sift_mem_allocset_create(caller, c"sift vacuum abandon".as_ptr())
                })?;
                let _cx_owned = McxtOwnedGuard::new(cx, false);
                let _sw = McxtSwitchGuard::switch(cx);
                let part_id = (*br.entry).part_id;
                let outputs = br.outputs;
                let prep_ptr = &raw mut br.xform_prep;
                pg_try_void(move || {
                    sift_transform_abort(rel, prep_ptr);
                    sift_spool_rewind(outputs);
                    let total = sift_spool_len(outputs);
                    let step = size_of::<CSiftPartDesc>() as u64;
                    let mut at = 0u64;
                    while at < total {
                        let mut d: CSiftPartDesc = zeroed();
                        sift_spool_read(outputs, (&raw mut d).cast(), size_of::<CSiftPartDesc>());
                        if d.header_blk == INVALID_BLOCK_NUMBER {
                            sift_compact_release_outputs_dv(rel, (&raw const d).cast());
                        } else {
                            sift_compact_release_outputs_quiet(
                                rel,
                                part_id,
                                (&raw mut d).cast(),
                                1,
                            );
                        }
                        sift_f2d_mcxt_reset(cx);
                        at += step;
                    }
                })?;
            } else {
                let prep_ptr = &raw mut br.xform_prep;
                pg_try_void(move || sift_transform_commit(rel, prep_ptr))?;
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
                sift_spool_close(outputs);
                sift_manifest_batch_end(list);
            })
        });
    }
}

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

#[inline]
pub(crate) unsafe fn sift_mem_allocset_exact_create(
    parent: *mut HostMemCtx,
    name: *const core::ffi::c_char,
) -> *mut HostMemCtx {
    // SAFETY: forwards opaque PG MemoryContext pointer across `HostMemCtx` alias.
    unsafe {
        crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_exact_create(parent.cast(), name)
            .cast()
    }
}
