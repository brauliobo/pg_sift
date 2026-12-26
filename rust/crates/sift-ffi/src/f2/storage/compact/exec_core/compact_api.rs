//! Direct C-ABI entrypoints replacing `src/col/f2/compact/compact.c` (848 C LOC):
//! `sift_compact_write_slice`, `sift_compact_batch_write`, and `sift_partition_compact_opts`.

use crate::f2c_preagg_derived_ffi::pdl_pg::derived_am::sift_derived_request_for_base;
use crate::maint_pg_ffi::pacer::sift_maint_worker_budget_bytes;
pub(crate) use crate::r3_core_ffi::crt::runtime::sift_part_lock_acquire;
use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_f2_compact::sink::SettledRows;
use sift_f2_compact::write_outputs::{OnlinePlan, WriteMode, compact_online, write_outputs};

use crate::f2b_scope_ffi::prebuilt_lineage_ffi::CSiftLineageFoldBuf;
use crate::f2d_storage_ffi::abi::{
    CExtent, CRelFileLocator, pg_alloc, sift_f2d_current_mcxt, sift_f2d_mcxt_switch,
    sift_f2d_rel_locator,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftCompactCut, CSiftPartDesc, CSiftPartSpec};
use crate::f2d_storage_ffi::compact_core_ffi::ext::{
    sift_compact_release_outputs, sift_compact_release_outputs_quiet,
};
use crate::f2d_storage_ffi::compact_core_ffi::{sift_compact_read_inputs, sift_rs_compact_bits_of};
use crate::f2d_storage_ffi::compact_exec_ffi::CSiftCompactResult;
use crate::f2d_storage_ffi::compact_sink_ffi::{
    CompactJobState, CompactOnlineState, PgCompact, sift_f2c_fold_finish,
};
use crate::f2d_storage_ffi::xform_draft_ffi::CSiftTransformDraft;
use crate::f2e_f2agg_ffi::synopsis::sift_col_plan_synopsis_refresh;
use crate::flip7_core_root::extent::{SiftExtVec, sift_ext_vec_add};
use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_core_ffi::memtrack::{CMemTracker, sift_mem_end, sift_mem_init_sub, sift_mem_used};
use crate::r3_core_ffi::part_lock::sift_part_lock_release;
use crate::r3_core_ffi::xid_cache::{CXidHorizonCache, sift_xid_horizon_init};
use crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_extents_push;

use super::batch_api::sift_compact_batch_record_xform;
use super::pg_try::{
    CSiftCompactBatch, CSiftCompactChunk, CSiftCompactIn, CSiftCompactSlice, PG_EXCLUSIVE_LOCK,
    SIFT_F2_LINEAGE_LOCK_BLKNO, SIFT_F2_SPLIT_LOCK_BLKNO, SIFT_PART_CHANGE, SIFT_PART_COMPACT,
    pg_try, pg_try_void, run_pg_call_out, sift_f2c_compact_visit, sift_f2c_holdoff_count,
    sift_f2c_interrupts_hold, sift_f2c_page_unlock, sift_maint_par_commit_unlock,
};
use super::xform_lineage_api::sift_transform_inline_ok;
use super::xform_log_api::sift_transform_dep_hint_end;

use crate::f2::storage::abi::consts::SIFT_COMPACT_JOIN_ONLY;
use crate::f2::storage::abi::consts::SIFT_COMPACT_TRY_JOIN;
const SIFT_COMPACT_DROP_DEAD: c_int = 2;
const SIFT_COMPACT_FAIL_NONE: c_int = 0;
const SIFT_COMPACT_FAIL_LOCK_BUSY: c_int = 1;
use crate::f2::storage::abi::consts::SIFT_COMPACT_PAR_DONE;
use crate::f2::storage::abi::consts::SIFT_COMPACT_PAR_OFF;
use crate::f2::storage::abi::consts::SIFT_COMPACT_PAR_UNSETTLED;
use crate::f2::storage::abi::consts::SIFT_PAG_BUDGET_SLACK;

#[inline]
unsafe fn sift_host_pin_heap() {
    unsafe { crate::f2::storage::compact::exec_core::batch_api::sift_host_pin_heap() };
}

#[inline]
unsafe fn sift_f2s_bridge_needed(rel: *mut c_void) -> bool {
    unsafe { crate::f2::scope::store::bridge_rt::sift_f2s_bridge_needed(rel) }
}

#[inline]
unsafe fn sift_f2s_bridge_finish(slot: c_int, committed: bool) {
    unsafe { crate::f2::scope::store::bridge_rt::sift_f2s_bridge_finish(slot, committed) };
}

#[inline]
unsafe fn sift_f2s_lineage_abort(rel: *mut c_void, lineage: *mut c_void) {
    unsafe { crate::f2::scope::store::lineage_api::sift_f2s_lineage_abort(rel, lineage) };
}

#[inline]
unsafe fn sift_derived_list_prepare(rel: *mut c_void) -> super::pg_try::CDerivedBuildViewBuf {
    {
        let _r = unsafe { crate::f2::preagg::lookup_host_rs::sift_derived_list_prepare(rel) };
        unsafe { core::ptr::read((&raw const _r).cast()) }
    }
}

#[inline]
unsafe fn sift_derived_list_view_end(view: *mut c_void) {
    unsafe { crate::f2::preagg::lookup_host_rs::sift_derived_list_view_end(view.cast()) };
}
use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::{
    sift_f2c_compact_note, sift_f2c_rel_is_table, sift_transform_has_preagg,
};

use super::rust_deps::{
    sift_fsm_note_orphans, sift_manifest_batch_expect, sift_manifest_batch_put,
    sift_manifest_batch_retire,
};

struct MemTrackerGuard {
    old: *mut HostMemCtx,
    mem: *mut CMemTracker,
}

impl Drop for MemTrackerGuard {
    fn drop(&mut self) {
        // SAFETY: restores caller MemoryContext and ends `SiftMemTracker`.
        unsafe {
            sift_f2d_mcxt_switch(self.old);
            sift_mem_end(self.mem);
        }
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_write_slice`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_compact_write_slice(
    rel: *mut c_void,
    part_id: u64,
    spec: *const CSiftPartSpec,
    in_slices: *const CSiftCompactSlice,
    nin: c_int,
    cut: *const CSiftCompactCut,
    bounds_hold: bool,
    horizon: u64,
    nparticipants: c_int,
    res: *mut CSiftCompactResult,
    wide: *mut SiftExtVec,
    out: *mut CSiftPartDesc,
    out_cap: c_int,
    nout: *mut c_int,
) -> c_int {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        run_pg_call_out(rel, SIFT_COMPACT_PAR_OFF, || {
            sift_f2c_compact_visit(38);
            let old = sift_f2d_current_mcxt();
            let mut mem: CMemTracker = zeroed();
            let mut hc: CXidHorizonCache = zeroed();
            let mem_ptr = &raw mut mem;
            let hc_ptr = &raw mut hc;
            let (rel_ext_init, ci) = pg_try(move || {
                sift_host_pin_heap();
                let cx = sift_mem_allocset_exact_create(old, c"f2_compact".as_ptr());
                sift_mem_init_sub(
                    mem_ptr,
                    c"f2_compact".as_ptr(),
                    cx.cast(),
                    true,
                    sift_maint_worker_budget_bytes(2 * nparticipants, 1),
                );
                sift_f2d_mcxt_switch(cx);
                ptr::write_bytes(res, 0, 1);
                sift_xid_horizon_init(hc_ptr, CFullTransactionId { value: horizon });
                let re = pg_alloc(ptr::null_mut(), size_of::<CExtent>(), false).cast::<CExtent>();
                let ci = pg_alloc(
                    ptr::null_mut(),
                    (nin.max(1) as usize) * size_of::<CSiftCompactIn>(),
                    true,
                )
                .cast::<CSiftCompactIn>();
                (re, ci)
            })?;
            let _guard = MemTrackerGuard { old, mem: mem_ptr };
            let mut eb = sift_abi::SiftErrBuf::default();
            for i in 0..nin.max(0) as usize {
                let sl = &*in_slices.add(i);
                let dst = &mut *ci.add(i);
                dst.d = *sl.part;
                dst.dir = sl.dir.cast_mut();
                dst.ngranules = sl.count;
                dst.g_lo = sl.lo;
                dst.g_hi = sl.hi;
                dst.share = true;
                let st = sift_rs_compact_bits_of(
                    rel,
                    sl.part.cast(),
                    sl.count,
                    sl.rows,
                    hc_ptr.cast(),
                    (&raw mut dst.dead).cast(),
                    &mut eb,
                );
                if st != sift_abi::SiftStatus::Ok {
                    return Err(crate::f2d_storage_ffi::err_from_buf(st, &eb));
                }
            }
            let mut rel_ext = rel_ext_init;
            let mut nrel: c_int = 0;
            let mut written: *mut CSiftPartDesc = ptr::null_mut();
            let mut job = CompactJobState::new(
                rel,
                part_id,
                ci,
                nin,
                spec,
                cut,
                bounds_hold,
                false,
                false,
                true,
                SIFT_COMPACT_TRY_JOIN,
                hc_ptr.cast(),
                SIFT_PAG_BUDGET_SLACK,
                ptr::null_mut(),
                res,
                &raw mut rel_ext,
                &raw mut nrel,
                mem_ptr,
                &raw mut written,
                nout,
                ptr::null_mut(),
                ptr::null_mut(),
            );
            let mut host = PgCompact::for_job(&mut job);
            let rep = write_outputs(
                &mut host,
                WriteMode {
                    slice: true,
                    ..WriteMode::default()
                },
                &mut SettledRows::default(),
            )?;
            let mut result = if rep.written {
                SIFT_COMPACT_PAR_DONE
            } else {
                SIFT_COMPACT_PAR_UNSETTLED
            };
            if *nout > out_cap {
                let wr = written;
                let no = *nout;
                pg_try_void(move || sift_compact_release_outputs(rel, part_id, wr.cast(), no))?;
                *nout = 0;
                result = SIFT_COMPACT_PAR_OFF;
            }
            if *nout > 0 {
                ptr::copy_nonoverlapping(written, out, *nout as usize);
            }
            sift_f2d_mcxt_switch(old);
            if result == SIFT_COMPACT_PAR_DONE {
                for i in 0..nrel.max(0) as usize {
                    sift_ext_vec_add(wide, rel_ext.add(i).cast());
                }
            }
            Ok(result)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_batch_write`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_batch_write(
    b: *mut CSiftCompactBatch,
    source: *mut c_void,
    n: c_int,
    mem: *mut CMemTracker,
    run: *mut CSiftCompactChunk,
    res: *mut CSiftCompactResult,
) -> bool {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        let rel = (*b).rel;
        run_pg_call_out(rel, false, || {
            sift_f2c_compact_visit(39);
            let br = &*b;
            let entry = &*br.entry;
            let id = entry.part_id;
            let total = entry.total_rows.saturating_sub(entry.total_dead);
            let mut hc: CXidHorizonCache = zeroed();
            let hc_ptr = &raw mut hc;
            let mut next: c_int = 0;
            let mut draft: CSiftTransformDraft = zeroed();
            let mut fbuf: CSiftLineageFoldBuf = zeroed();
            fbuf.cx = sift_f2d_current_mcxt();
            let horizon = br.horizon;
            let (in_ptr, need_bridge, need_xform, inline_ok, rows) = pg_try(move || {
                sift_xid_horizon_init(hc_ptr, CFullTransactionId { value: horizon });
                let nb = sift_f2s_bridge_needed(rel);
                let nx = nb || sift_transform_has_preagg(rel);
                let ins = sift_compact_read_inputs(
                    rel,
                    id,
                    ptr::null(),
                    0,
                    ptr::null(),
                    n,
                    hc_ptr.cast(),
                    source,
                )
                .cast::<CSiftCompactIn>();
                let iok = nx
                    && sift_transform_inline_ok(
                        rel,
                        nb,
                        (&raw const (*ins).d).cast(),
                        size_of::<CSiftCompactIn>(),
                        n,
                    );
                let mut r_sum = 0u64;
                for i in 0..n.max(0) as usize {
                    let d = &(*ins.add(i)).d;
                    r_sum += d.nrows - d.nrows.min(d.ndead);
                }
                let dv = sift_derived_list_prepare(rel);
                ptr::copy_nonoverlapping(
                    (&raw const dv).cast::<u8>(),
                    (*run).derived.as_mut_ptr(),
                    280,
                );
                (ins, nb, nx, iok, r_sum)
            })?;
            let mut ext: *mut CExtent =
                pg_alloc(ptr::null_mut(), size_of::<CExtent>(), false).cast();
            draft.inline_ok = inline_ok;
            let slack = if total > 0 {
                SIFT_PAG_BUDGET_SLACK * rows / total
            } else {
                SIFT_PAG_BUDGET_SLACK
            };
            let mut job = CompactJobState::new(
                rel,
                id,
                in_ptr,
                n,
                br.spec,
                &raw const br.cut,
                true,
                false,
                false,
                false,
                SIFT_COMPACT_TRY_JOIN,
                hc_ptr.cast(),
                slack,
                (*run).derived.as_mut_ptr().cast(),
                res,
                &raw mut ext,
                &raw mut next,
                mem,
                &raw mut (*run).out,
                &raw mut (*run).nout,
                if need_bridge {
                    &raw mut fbuf
                } else {
                    ptr::null_mut()
                },
                if need_xform {
                    &raw mut draft
                } else {
                    ptr::null_mut()
                },
            );
            let mut host = PgCompact::for_job(&mut job);
            let rep = write_outputs(&mut host, WriteMode::default(), &mut SettledRows::default())?;
            let done = rep.written;
            let gp = rep.granules_preserved;
            let draft_ptr = &raw mut draft;
            let fbuf_ptr = &raw const fbuf;
            let ext_ptr = &raw mut ext;
            let next_ptr = &raw mut next;
            pg_try_void(move || {
                if done
                    && need_xform
                    && !(*draft_ptr).embedded
                    && (need_bridge || (*draft_ptr).populated)
                {
                    sift_compact_batch_record_xform(
                        b,
                        draft_ptr,
                        (&raw const (*in_ptr).d).cast(),
                        size_of::<CSiftCompactIn>(),
                        n,
                        (*run).out,
                        (*run).nout,
                        gp,
                        (*res).dead_dropped,
                        (*res).aborted_dropped,
                        if need_bridge { fbuf_ptr } else { ptr::null() },
                    );
                }
                for i in 0..n.max(0) as usize {
                    let ci = &*in_ptr.add(i);
                    if !done {
                        sift_manifest_batch_put((*b).list, &ci.d);
                    } else {
                        sift_manifest_batch_expect((*b).list, &ci.d, ci.dead.stream_len);
                        sift_dv_extents_push(rel, (&raw const ci.d).cast(), ext_ptr, next_ptr);
                    }
                }
                if done {
                    sift_manifest_batch_retire((*b).list, *ext_ptr, *next_ptr);
                }
            })?;
            Ok(done)
        })
    }
}

struct OnlineLocksGuard {
    run: *mut CompactOnlineState,
    root: *mut HostMemCtx,
}

impl Drop for OnlineLocksGuard {
    fn drop(&mut self) {
        // SAFETY: mirrors `PG_FINALLY(_locks)` in `sift_partition_compact_opts`.
        unsafe {
            let run = &mut *self.run;
            let rel = run.job.rel;
            let part_id = run.job.part_id;
            if run.commit_locked {
                sift_maint_par_commit_unlock(run.commit_holdoff);
            }
            if run.dep_hint {
                sift_transform_dep_hint_end();
            }
            sift_f2s_bridge_finish(run.bridge_slot, run.committed);
            if run.part_locked {
                sift_part_lock_release(rel, part_id as u32, SIFT_PART_CHANGE, PG_EXCLUSIVE_LOCK);
            }
            if run.lineage_locked {
                sift_f2c_page_unlock(rel, SIFT_F2_LINEAGE_LOCK_BLKNO);
            }
            if run.split_locked {
                sift_f2c_page_unlock(rel, SIFT_F2_SPLIT_LOCK_BLKNO);
            }
            sift_part_lock_release(rel, part_id as u32, SIFT_PART_COMPACT, PG_EXCLUSIVE_LOCK);
            sift_f2d_mcxt_switch(self.root);
            sift_derived_list_view_end(run.derived.as_mut_ptr().cast());
        }
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_partition_compact_opts`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_partition_compact_opts(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    gens: *const u64,
    ngens: c_int,
    spec: *const CSiftPartSpec,
    cut: CSiftCompactCut,
    horizon: u64,
    action: c_int,
    keep_level: bool,
    keep_dead: bool,
    scoped: bool,
    res: *mut CSiftCompactResult,
) -> bool {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        run_pg_call_out(rel, false, || {
            let old = sift_f2d_current_mcxt();
            let holdoff = sift_f2c_holdoff_count();
            let mut mem: CMemTracker = zeroed();
            let mem_ptr = &raw mut mem;
            let root = pg_try(move || {
                sift_host_pin_heap();
                let rcx = sift_mem_allocset_exact_create(old, c"f2_compact".as_ptr());
                sift_mem_init_sub(
                    mem_ptr,
                    c"f2_compact".as_ptr(),
                    rcx.cast(),
                    true,
                    sift_maint_worker_budget_bytes(2, 1),
                );
                sift_f2d_mcxt_switch(rcx);
                ptr::write_bytes(res, 0, 1);
                rcx
            })?;
            let _outer_mem = MemTrackerGuard { old, mem: mem_ptr };

            let cut_local = cut;
            let mut run = Box::new(CompactOnlineState {
                job: CompactJobState::new(
                    rel,
                    part_id,
                    ptr::null_mut(),
                    ngens,
                    spec,
                    &raw const cut_local,
                    false,
                    keep_level,
                    keep_dead,
                    false,
                    action,
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                    res,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    mem_ptr,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ),
                key_lo,
                gens,
                horizon,
                entry: zeroed(),
                edit: [0u8; 384],
                out: ptr::null_mut(),
                nout: 0,
                parts: ptr::null_mut(),
                nparts: 0,
                by_gen: [0u8; 32],
                rel_ext: ptr::null_mut(),
                nrel: 0,
                unsettled: zeroed(),
                delta: zeroed(),
                hc: zeroed(),
                bridge_slot: -1,
                committed: false,
                need_bridge: scoped,
                need_lineage: false,
                split_locked: false,
                lineage_locked: false,
                part_locked: false,
                commit_locked: false,
                dep_hint: false,
                commit_holdoff: 0,
                fold_buf: zeroed(),
                draft: zeroed(),
                lineage: [0u8; 80],
                derived: [0u8; 280],
            });
            let run_ptr: *mut CompactOnlineState = &mut *run;
            (*run_ptr).job.out = &raw mut (*run_ptr).out;
            (*run_ptr).job.nout = &raw mut (*run_ptr).nout;
            (*run_ptr).job.rel_ext = &raw mut (*run_ptr).rel_ext;
            (*run_ptr).job.nrel = &raw mut (*run_ptr).nrel;

            let body_res: Result<bool, sift_host::SiftError> = (|| {
                let got_compact = pg_try(move || {
                    sift_part_lock_acquire(
                        rel,
                        part_id as u32,
                        SIFT_PART_COMPACT,
                        PG_EXCLUSIVE_LOCK,
                        true,
                    )
                })?;
                if !got_compact {
                    (*res).fail_reason = SIFT_COMPACT_FAIL_LOCK_BUSY;
                    return Ok(false);
                }
                let done = {
                    let _locks = OnlineLocksGuard { run: run_ptr, root };
                    let asked = OnlinePlan {
                        keep_dead,
                        join_only: action == SIFT_COMPACT_JOIN_ONLY,
                        drop_dead_only: action == SIFT_COMPACT_DROP_DEAD,
                        ..OnlinePlan::default()
                    };
                    let mut host =
                        PgCompact::for_online(&mut *run_ptr, ngens.max(0) as usize, asked);
                    let fail = compact_online(&mut host)?;
                    let fail_i = fail.map_or(SIFT_COMPACT_FAIL_NONE, |f| f as c_int);
                    (*res).fail_reason = fail_i;
                    fail_i == SIFT_COMPACT_FAIL_NONE
                };
                if (*run_ptr).committed {
                    let fold = (*run_ptr).job.fold;
                    pg_try_void(move || {
                        if !fold.is_null() {
                            sift_f2c_fold_finish(fold, true, sift_f2c_holdoff_count());
                        }
                        let _ = sift_mem_used(mem_ptr);
                        sift_col_plan_synopsis_refresh(rel, sift_f2c_rel_is_table(rel), true);
                        sift_derived_request_for_base(rel);
                    })?;
                }
                Ok(done)
            })();

            match body_res {
                Ok(done) => {
                    sift_f2c_compact_note(res, action == SIFT_COMPACT_JOIN_ONLY, done);
                    Ok(done)
                }
                Err(err) => {
                    sift_f2d_mcxt_switch(old);
                    sift_f2c_interrupts_hold(true);
                    if !(*run_ptr).job.fold.is_null() {
                        sift_f2c_fold_finish(
                            (*run_ptr).job.fold,
                            (*run_ptr).committed,
                            holdoff + 1,
                        );
                    }
                    if !(*run_ptr).committed {
                        sift_f2s_lineage_abort(rel, (*run_ptr).lineage.as_mut_ptr().cast());
                        sift_compact_release_outputs_quiet(
                            rel,
                            part_id,
                            (*run_ptr).out.cast(),
                            (*run_ptr).nout,
                        );
                        let mut loc = CRelFileLocator::default();
                        sift_f2d_rel_locator(rel, &mut loc);
                        sift_fsm_note_orphans(&loc);
                    }
                    sift_f2c_interrupts_hold(false);
                    Err(err)
                }
            }
        })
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
