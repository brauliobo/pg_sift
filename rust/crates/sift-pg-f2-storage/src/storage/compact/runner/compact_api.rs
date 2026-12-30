use crate::f2::storage::abi::base::{
    CExtent, CRelFileLocator, pg_alloc, sift_f2d_current_mcxt, sift_f2d_rel_locator,
};
use crate::f2::storage::abi::consts::{SIFT_COMPACT_JOIN_ONLY, SIFT_COMPACT_TRY_JOIN};
use crate::f2::storage::abi::structs::{CSiftCompactCut, CSiftPartDesc, CSiftPartSpec};
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::runner::part_io::{
    sift_compact_release_outputs, sift_compact_release_outputs_quiet,
};
use crate::f2::storage::compact::runner::{sift_compact_read_inputs, sift_rs_compact_bits_of};
use crate::f2::storage::compact::sink::{
    CompactJobState, CompactOnlineState, PgCompact, sift_f2c_fold_finish,
};
use crate::f2::storage::compact::xform::draft::CSiftTransformDraft;
use crate::f2::storage::l0::delvec::api::sift_dv_extents_push;
pub use crate::host::sift_part_lock_acquire;
use crate::host::{CSiftLineageFoldBuf, sift_col_plan_synopsis_refresh, sift_part_lock_release};
use crate::host::{CXidHorizonCache, sift_xid_horizon_init};
use crate::host::{sift_derived_request_for_base, sift_maint_worker_budget_bytes};
use crate::host::{sift_mem_end, sift_mem_init_sub, sift_mem_used};
use crate::storage::compact::runner::batch_api::sift_compact_batch_record_xform;
use crate::storage::compact::runner::pg_try::{
    CSiftCompactBatch, CSiftCompactChunk, CSiftCompactIn, CSiftCompactSlice, PG_EXCLUSIVE_LOCK,
    SIFT_F2_LINEAGE_LOCK_BLKNO, SIFT_F2_SPLIT_LOCK_BLKNO, SIFT_PART_CHANGE, SIFT_PART_COMPACT,
    pg_try, pg_try_void, run_pg_call_out, sift_f2c_compact_visit, sift_f2c_holdoff_count,
    sift_f2c_interrupts_hold, sift_f2c_page_unlock, sift_maint_par_commit_unlock,
};
use crate::storage::compact::runner::xform_lineage_api::sift_transform_inline_ok;
use crate::storage::compact::runner::xform_log_api::sift_transform_dep_hint_end;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_compact::sink::SettledRows;
use sift_f2_compact::write_outputs::{OnlinePlan, WriteMode, compact_online, write_outputs};
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::common::CFullTransactionId;
use sift_pg_core::sys::root::extent::{SiftExtVec, sift_ext_vec_add};
const SIFT_COMPACT_PURGE_DEAD: c_int = 2;
const SIFT_COMPACT_FAIL_NONE: c_int = 0;
const SIFT_COMPACT_FAIL_LOCK_BUSY: c_int = 1;
use crate::f2::storage::abi::consts::{
    SIFT_COMPACT_PAR_DONE, SIFT_COMPACT_PAR_OFF, SIFT_COMPACT_PAR_UNSETTLED, SIFT_PAG_BUDGET_SLACK,
};
#[inline]
fn sift_host_pin_heap() {
    unsafe { crate::f2::storage::compact::runner::batch_api::sift_host_pin_heap() };
}
use crate::f2::storage::compact::runner::batch_api::sift_f2s_bridge_needed;
#[inline]
fn sift_f2s_bridge_finish(slot: c_int, committed: bool) {
    unsafe { crate::host::sift_f2s_bridge_finish(slot, committed) };
}
#[inline]
pub unsafe fn sift_f2s_lineage_abort(rel: *mut HostRel, lineage: *mut c_void) {
    unsafe { crate::host::sift_f2s_lineage_abort(rel, lineage) };
}
#[inline]
unsafe fn sift_derived_list_prepare(
    rel: *mut HostRel,
) -> crate::storage::compact::runner::pg_try::CDerivedBuildViewBuf {
    {
        let _r = unsafe { crate::host::sift_derived_list_prepare(rel) };
        unsafe { core::ptr::read((&raw const _r).cast()) }
    }
}
use crate::f2::storage::compact::runner::batch_api::sift_derived_list_view_end;
use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2c_compact_note, sift_f2c_rel_is_table, sift_transform_has_preagg,
};
use crate::storage::compact::runner::rust_deps::{
    sift_fsm_note_orphans, sift_manifest_batch_expect, sift_manifest_batch_put,
    sift_manifest_batch_retire,
};
struct MemTrackerGuard {
    mcxt: Option<sift_pg_base::pg::PgMcxtGuard>,
    mem: *mut CMemTracker,
}
impl Drop for MemTrackerGuard {
    fn drop(&mut self) {
        self.mcxt.take();
        unsafe {
            sift_mem_end(self.mem);
        }
    }
}

pub unsafe fn sift_compact_write_slice(
    rel: *mut HostRel,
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
    unsafe {
        run_pg_call_out(rel, SIFT_COMPACT_PAR_OFF, || {
            sift_f2c_compact_visit(38);
            let old = sift_f2d_current_mcxt();
            let mut mem: CMemTracker = FromZeros::new_zeroed();
            let mut hc: CXidHorizonCache = FromZeros::new_zeroed();
            let mem_ptr = &raw mut mem;
            let hc_ptr = &raw mut hc;
            let (cx, rel_ext_init, ci) = pg_try(move || {
                sift_host_pin_heap();
                let cx = sift_mem_allocset_exact_create(old, c"f2_compact".as_ptr());
                sift_mem_init_sub(
                    mem_ptr,
                    c"f2_compact".as_ptr(),
                    cx,
                    true,
                    sift_maint_worker_budget_bytes(2 * nparticipants, 1),
                );
                *res = sift_pg_base::zero::FromZeros::new_zeroed();
                sift_xid_horizon_init(hc_ptr, CFullTransactionId { value: horizon });
                let re = pg_alloc(cx, size_of::<CExtent>(), false).cast::<CExtent>();
                let ci = pg_alloc(
                    cx,
                    (nin.max(1) as usize) * size_of::<CSiftCompactIn>(),
                    true,
                )
                .cast::<CSiftCompactIn>();
                (cx, re, ci)
            })?;
            let mut _guard = MemTrackerGuard {
                mcxt: Some(sift_pg_base::pg::PgMcxtGuard::switch(cx)),
                mem: mem_ptr,
            };
            for (i, sl) in sift_pg_base::guard::opt_slice(in_slices, nin.max(0) as usize)
                .iter()
                .enumerate()
            {
                let dst = &mut *ci.add(i);
                dst.d = *sl.part;
                dst.dir = sl.dir.cast_mut();
                dst.ngranules = sl.count;
                dst.g_lo = sl.lo;
                dst.g_hi = sl.hi;
                dst.share = true;
                sift_rs_compact_bits_of(
                    rel,
                    sl.part.cast(),
                    sl.count,
                    sl.rows,
                    hc_ptr.cast(),
                    (&raw mut dst.dead).cast(),
                )?;
            }
            let mut rel_ext = rel_ext_init;
            let mut nrel: c_int = 0;
            let mut written = ptr::null_mut();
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
                let (wr, no) = (written, *nout);
                pg_try_void(move || sift_compact_release_outputs(rel, part_id, wr.cast(), no))?;
                *nout = 0;
                result = SIFT_COMPACT_PAR_OFF;
            }
            if *nout > 0 {
                sift_pg_base::guard::copy_opt(written, out, (*nout).max(0) as usize);
            }
            _guard.mcxt.take();
            if result == SIFT_COMPACT_PAR_DONE {
                for i in 0..nrel.max(0) as usize {
                    sift_ext_vec_add(wide, rel_ext.add(i).cast());
                }
            }
            Ok(result)
        })
    }
}
pub unsafe fn sift_compact_batch_write(
    b: *mut CSiftCompactBatch,
    source: *mut c_void,
    n: c_int,
    mem: *mut CMemTracker,
    run: *mut CSiftCompactChunk,
    res: *mut CSiftCompactResult,
) -> bool {
    unsafe {
        let rel = (*b).rel;
        run_pg_call_out(rel, false, || {
            sift_f2c_compact_visit(39);
            let br = &*b;
            let entry = &*br.entry;
            let id = entry.part_id;
            let total = entry.total_rows.saturating_sub(entry.total_dead);
            let mut hc: CXidHorizonCache = FromZeros::new_zeroed();
            let hc_ptr = &raw mut hc;
            let mut next: c_int = 0;
            let mut draft: CSiftTransformDraft = FromZeros::new_zeroed();
            let mut fbuf: CSiftLineageFoldBuf = FromZeros::new_zeroed();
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
                sift_pg_base::guard::copy_opt(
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
            let (done, gp) = (rep.written, rep.granules_preserved);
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
                for ci in sift_pg_base::guard::opt_slice(in_ptr, n.max(0) as usize) {
                    if !done {
                        sift_manifest_batch_put((*b).list.cast(), &ci.d);
                    } else {
                        sift_manifest_batch_expect((*b).list.cast(), &ci.d, ci.dead.stream_len);
                        sift_dv_extents_push(rel, (&raw const ci.d).cast(), ext_ptr, next_ptr);
                    }
                }
                if done {
                    sift_manifest_batch_retire((*b).list.cast(), *ext_ptr, *next_ptr);
                }
            })?;
            Ok(done)
        })
    }
}
struct OnlineLocksGuard {
    run: *mut CompactOnlineState,
    mcxt: Option<sift_pg_base::pg::PgMcxtGuard>,
}
impl Drop for OnlineLocksGuard {
    fn drop(&mut self) {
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
            self.mcxt.take();
            sift_derived_list_view_end(run.derived.as_mut_ptr().cast());
        }
    }
}
pub unsafe extern "C" fn sift_partition_compact_opts(
    rel: *mut HostRel,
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
    unsafe {
        run_pg_call_out(rel, false, || {
            let old = sift_f2d_current_mcxt();
            let holdoff = sift_f2c_holdoff_count();
            let mut mem: CMemTracker = FromZeros::new_zeroed();
            let mem_ptr = &raw mut mem;
            let root = pg_try(move || {
                sift_host_pin_heap();
                let rcx = sift_mem_allocset_exact_create(old, c"f2_compact".as_ptr());
                sift_mem_init_sub(
                    mem_ptr,
                    c"f2_compact".as_ptr(),
                    rcx,
                    true,
                    sift_maint_worker_budget_bytes(2, 1),
                );
                *res = sift_pg_base::zero::FromZeros::new_zeroed();
                rcx
            })?;
            let mut _outer_mem = MemTrackerGuard {
                mcxt: Some(sift_pg_base::pg::PgMcxtGuard::switch(root)),
                mem: mem_ptr,
            };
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
                entry: FromZeros::new_zeroed(),
                edit: [0u8; 384],
                out: ptr::null_mut(),
                nout: 0,
                parts: ptr::null_mut(),
                nparts: 0,
                rel_ext: ptr::null_mut(),
                nrel: 0,
                unsettled: FromZeros::new_zeroed(),
                delta: FromZeros::new_zeroed(),
                hc: FromZeros::new_zeroed(),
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
                fold_buf: FromZeros::new_zeroed(),
                draft: FromZeros::new_zeroed(),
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
                    let _locks = OnlineLocksGuard {
                        run: run_ptr,
                        mcxt: Some(sift_pg_base::pg::PgMcxtGuard::switch(root)),
                    };
                    let asked = OnlinePlan {
                        keep_dead,
                        join_only: action == SIFT_COMPACT_JOIN_ONLY,
                        drop_dead_only: action == SIFT_COMPACT_PURGE_DEAD,
                        ..OnlinePlan::default()
                    };
                    let mut host =
                        PgCompact::for_online(&mut *run_ptr, ngens.max(0) as usize, asked);
                    let fail = compact_online(&mut host)?;
                    let fail_i = fail.map_or(SIFT_COMPACT_FAIL_NONE, |f| f as i32);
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
                        sift_derived_request_for_base(rel.cast());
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
                    _outer_mem.mcxt.take();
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
pub(crate) use crate::f2::storage::compact::runner::batch_api::sift_mem_allocset_exact_create;
