//! Direct C-ABI entrypoints replacing `src/col/f2/compact/batch.c` (267 C LOC).

use crate::host::sift_derived_request_for_base;
use crate::host::sift_maint_step_active;
use crate::host::sift_maint_worker_budget_bytes;
pub use crate::host::sift_part_lock_acquire;
pub(crate) use crate::host::sift_wal_snapshot_conflict;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::format::SIFT_PART_FLAG_UNFROZEN;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};

use crate::f2::storage::abi::base::{
    pg_alloc, pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_delete, sift_f2d_mcxt_reset,
    sift_f2d_mcxt_switch, sift_f2d_repalloc_huge,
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
use crate::host::{sift_mem_budget_bytes, sift_mem_end, sift_mem_init_sub, sift_mem_used};
use sift_pg_base::abi::engine::CMemTracker;

use crate::storage::compact::runner::compact_api::sift_compact_batch_write;
use crate::storage::compact::runner::pg_try::CSiftCompactBatch;
use crate::storage::compact::runner::pg_try::CSiftCompactChunk;
use crate::storage::compact::runner::pg_try::CommitLockGuard;
use crate::storage::compact::runner::pg_try::DepHintGuard;
use crate::storage::compact::runner::pg_try::McxtOwnedGuard;
use crate::storage::compact::runner::pg_try::McxtSwitchGuard;
use crate::storage::compact::runner::pg_try::PG_EXCLUSIVE_LOCK;
use crate::storage::compact::runner::pg_try::PageLockGuard;
use crate::storage::compact::runner::pg_try::PartLockGuard;
use crate::storage::compact::runner::pg_try::SIFT_BLCKSZ;
use crate::storage::compact::runner::pg_try::SIFT_BUDGET_MAINT_MEM;
use crate::storage::compact::runner::pg_try::SIFT_F2_LINEAGE_LOCK_BLKNO;
use crate::storage::compact::runner::pg_try::SIFT_MAX_PART_LEVEL;
use crate::storage::compact::runner::pg_try::SIFT_PART_CHANGE;
use crate::storage::compact::runner::pg_try::pg_try;
use crate::storage::compact::runner::pg_try::pg_try_void;
use crate::storage::compact::runner::pg_try::run_pg_call;
use crate::storage::compact::runner::pg_try::run_pg_call_out;
use crate::storage::compact::runner::pg_try::sift_f2c_compact_visit;
use crate::storage::compact::runner::pg_try::sift_f2c_interrupts_hold;
use crate::storage::compact::runner::xform_lineage_api::sift_transform_collect_inline_inputs;
use crate::storage::compact::runner::xform_lineage_api::sift_transform_draft_add_folds;
use crate::storage::compact::runner::xform_lineage_api::sift_transform_draft_capture_generic;
use crate::storage::compact::runner::xform_lineage_api::sift_transform_draft_clone;
use crate::storage::compact::runner::xform_log_api::sift_transform_abort;
use crate::storage::compact::runner::xform_log_api::sift_transform_commit;
use crate::storage::compact::runner::xform_log_api::sift_transform_dep_hint_begin;
use crate::storage::compact::runner::xform_log_api::sift_transform_prepare_batch;

use crate::storage::compact::runner::rust_deps::sift_col_meta_maybe_upgrade_24;
use crate::storage::compact::runner::rust_deps::sift_fsm_meta_pool_drain;
use crate::storage::compact::runner::rust_deps::sift_manifest_batch_begin;
use crate::storage::compact::runner::rust_deps::sift_manifest_batch_end;
use crate::storage::compact::runner::rust_deps::sift_manifest_batch_publish;
use crate::storage::compact::runner::rust_deps::sift_manifest_batch_put;
use crate::storage::compact::runner::rust_deps::sift_manifest_batch_retire;
use crate::storage::compact::runner::rust_deps::sift_manifest_batch_set_scope_ref;

pub(crate) use crate::c::sift_host_pin_heap;

#[inline]
pub unsafe fn sift_derived_list_view_end(view: *mut c_void) {
    unsafe { crate::host::sift_derived_list_view_end(view.cast()) };
}

pub use crate::host::sift_f2s_bridge_needed;

#[inline]
pub unsafe fn sift_f2s_bridge_begin(
    rel: *mut HostRel,
    part_id: u64,
    inputs: *const c_char,
    stride: usize,
    nold: c_int,
    outputs: *const CSiftPartDesc,
    nnew: c_int,
) -> c_int {
    unsafe {
        crate::host::sift_f2s_bridge_begin(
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
use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2c_bridge_slot_push, sift_f2c_bridge_slots_finish, sift_f2c_compact_note,
};

use sift_pg_core::sys::runtime::spool::{
    sift_spool_budget, sift_spool_close, sift_spool_len, sift_spool_read, sift_spool_rewind,
    sift_spool_write,
};

fn batch_output_budget(entry: *const CSiftPartitionEntry) -> usize {
    let est_parts = if !entry.is_null() {
        // SAFETY: `entry` validated non-null.
        let e = unsafe { &*entry };
        (e.nparts as usize).max((e.total_bytes as usize) / SIFT_BLCKSZ as usize)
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
pub unsafe fn sift_compact_batch_begin(b: *mut CSiftCompactBatch, version: u64) {
    // SAFETY: zero live `Drop` locals across throwing PG/manifest calls.
    unsafe {
        let br = &mut *b;
        sift_host_pin_heap();
        sift_fsm_meta_pool_drain(br.rel);
        sift_col_meta_maybe_upgrade_24(br.rel);
        let ksig = sift_f2_spec_key_sig(br.spec);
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
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_compact_batch_record_xform(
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
        let mut promoted = ptr::null_mut();
        let nprom =
            sift_transform_collect_inline_inputs(br.rel, inputs, stride, nold, &mut promoted);
        for i in 0..nprom.max(0) as usize {
            batch_push_xform(b, *promoted.add(i));
        }
        if !promoted.is_null() {
            pg_free(promoted);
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
    res: &mut CSiftCompactResult,
) {
    // SAFETY: copies staged output descriptors into manifest batch & spool.
    unsafe {
        sift_f2c_compact_visit(32);
        let br = &mut *b;
        let rr = &mut *run;
        res.nparts_out = rr.nout;
        for i in 0..rr.nout.max(0) as usize {
            let d = &mut *rr.out.add(i);
            sift_manifest_batch_put(br.list, d);
            br.plan_rewrites |= d.level == SIFT_MAX_PART_LEVEL as u8
                || (d.flags & SIFT_PART_FLAG_UNFROZEN as u16) != 0;
            sift_spool_write(
                br.outputs,
                ptr::from_ref(d).cast(),
                size_of::<CSiftPartDesc>(),
            );
            d.header_blk = INVALID_BLOCK_NUMBER;
        }
        rr.nout = 0;
        br.stripped = br.stripped.max(res.stripped);
        br.changed = true;
    }
}

struct StageCleanupGuard {
    rel: *mut HostRel,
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

/// Fallible core of `sift_compact_batch_stage`.
///
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants.
pub unsafe fn sift_compact_batch_stage_try(
    b: *mut CSiftCompactBatch,
    source: *mut c_void,
    n: c_int,
) -> Result<u64, sift_host::SiftError> {
    unsafe {
        let rel = (*b).rel;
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
                cx,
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
                    stage_outputs(b, run, &mut *res_ptr);
                }
                let _ = sift_mem_used(mem_ptr);
                ok
            })?
        };
        sift_f2c_compact_note(&res, false, done);
        Ok(if done { res.bytes_out } else { 0 })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_batch_stage`.
pub unsafe fn sift_compact_batch_stage(
    b: *mut CSiftCompactBatch,
    source: *mut c_void,
    n: c_int,
) -> u64 {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        let rel = (*b).rel;
        run_pg_call_out(rel, 0u64, || sift_compact_batch_stage_try(b, source, n))
    }
}

/// Fallible core of `sift_compact_batch_publish`.
///
/// # Safety
/// `b` must point to a valid `SiftCompactBatch`.
pub unsafe fn sift_compact_batch_publish_try(
    b: *mut CSiftCompactBatch,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let rel = (*b).rel;
        let br = &mut *b;
        if !br.changed {
            return Ok(false);
        }
        let bg = sift_maint_step_active();
        let stripped = br.stripped;
        pg_try_void(move || {
            crate::storage::compact::runner::f2cv_op::sift_f2c_gate_compact();
            crate::storage::compact::runner::f2cv_op::sift_f2c_gate_release();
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
        pg_try_void(move || sift_derived_request_for_base(rel.cast()))?;
        Ok(true)
    }
}

/// # Safety
/// `b` must point to a valid `SiftCompactBatch`.
pub unsafe fn sift_compact_batch_publish(
    b: *mut CSiftCompactBatch,
) -> Result<bool, sift_host::SiftError> {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        let rel = (*b).rel;
        let _ = rel;
        sift_compact_batch_publish_try(b)
    }
}

/// # Safety
/// `b` must point to a valid `SiftCompactBatch`.
pub unsafe fn sift_compact_batch_end(b: *mut CSiftCompactBatch) {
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

pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;

pub(crate) use crate::host::sift_mem_allocset_exact_create;
