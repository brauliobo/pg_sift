use crate::f2::storage::abi::base::{CExtent, pg_alloc, sift_f2d_current_mcxt};
use crate::f2::storage::abi::consts::{SIFT_COMPACT_JOIN_ONLY, SIFT_COMPACT_TRY_JOIN};
use crate::f2::storage::abi::structs::{CSiftCompactCut, CSiftPartDesc, CSiftPartSpec};
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::job::{Asked, CompactFold, CompactJob, Inputs, Outputs, Released};
use crate::f2::storage::compact::runner::online::{
    CompactLocks, DerivedView, LineagePrepared, OnlineLocks, OnlineRun, Target,
};
use crate::f2::storage::compact::runner::part_io::{sift_compact_release_outputs, sift_compact_release_outputs_quiet};
use crate::f2::storage::compact::runner::{InputSource, sift_compact_bits_of, sift_compact_read_inputs};
use crate::f2::storage::compact::sink::{PgCompact, sift_f2c_fold_finish};
use crate::f2::storage::compact::xform::draft::CSiftTransformDraft;
use crate::f2::storage::l0::delvec::api::sift_dv_extents_push;
use crate::host::CSiftLineageFoldBuf;
use crate::host::CXidHorizonCache;
use crate::storage::compact::runner::batch_api::sift_compact_batch_record_xform;
use crate::storage::compact::runner::pg_try::{
    CSiftCompactBatch, CSiftCompactChunk, CSiftCompactIn, CSiftCompactSlice, pg_try, pg_try_void, run_pg_call_out,
    sift_f2c_compact_visit,
};
use crate::storage::compact::runner::xform_lineage_api::sift_transform_inline_ok;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_f2_compact::sink::SettledRows;
use sift_f2_compact::write_outputs::{OnlinePlan, WriteMode, compact_online, write_outputs};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{LockMode, PartLock, PgMcxtGuard, RelFields as _, xact};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::common::CFullTransactionId;
use sift_pg_core::sys::root::extent::SiftExtVec;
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
#[inline]
pub unsafe fn sift_f2s_lineage_abort(rel: &HostRel, lineage: *mut c_void) {
    unsafe { (crate::host::bindings().scope.sift_f2s_lineage_abort)(rel.as_ptr(), lineage) };
}
use crate::f2::storage::compact::runner::f2cv_op::{sift_f2c_compact_note, sift_transform_has_preagg};
use crate::storage::compact::runner::rust_deps::{
    sift_fsm_note_orphans, sift_manifest_batch_expect, sift_manifest_batch_put, sift_manifest_batch_retire,
};
struct MemTrackerGuard {
    mcxt: Option<sift_pg_base::pg::PgMcxtGuard>,
    mem: *mut CMemTracker,
}
impl Drop for MemTrackerGuard {
    fn drop(&mut self) {
        self.mcxt.take();
        unsafe {
            (crate::host::bindings().crt.sift_mem_end)(self.mem);
        }
    }
}

pub unsafe fn sift_compact_write_slice(
    rel: &HostRel,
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
                let cx = (crate::host::bindings().crt.sift_mem_allocset_exact_create)(old, c"f2_compact".as_ptr());
                (crate::host::bindings().crt.sift_mem_init_sub)(
                    mem_ptr,
                    c"f2_compact".as_ptr(),
                    cx,
                    true,
                    (crate::host::bindings().maint.sift_maint_worker_budget_bytes)(2 * nparticipants, 1),
                );
                *res = sift_pg_base::zero::FromZeros::new_zeroed();
                (crate::host::bindings().crt.sift_xid_horizon_init)(hc_ptr, CFullTransactionId { value: horizon });
                let re = pg_alloc(cx.as_ref(), size_of::<CExtent>(), false).cast::<CExtent>();
                let ci = pg_alloc(cx.as_ref(), (nin.max(1) as usize) * size_of::<CSiftCompactIn>(), true)
                    .cast::<CSiftCompactIn>();
                (cx, re, ci)
            })?;
            let mut _guard = MemTrackerGuard { mcxt: Some(sift_pg_base::pg::PgMcxtGuard::switch(cx)), mem: mem_ptr };
            for (i, sl) in sift_pg_base::guard::opt_slice(in_slices, nin.max(0) as usize).iter().enumerate() {
                let dst = &mut *ci.add(i);
                dst.d = *sl.part;
                dst.dir = sl.dir.cast_mut();
                dst.ngranules = sl.count;
                dst.g_lo = sl.lo;
                dst.g_hi = sl.hi;
                dst.share = true;
                dst.dead = sift_compact_bits_of(
                    rel,
                    &dst.d,
                    sift_pg_base::guard::opt_slice(sl.rows, sl.count as usize),
                    &mut *hc_ptr,
                )?;
            }
            let mut rel_ext = rel_ext_init;
            let mut nrel: c_int = 0;
            let mut written = ptr::null_mut();
            let asked = Asked {
                action: SIFT_COMPACT_TRY_JOIN,
                bounds_hold,
                slice: true,
                slack: SIFT_PAG_BUDGET_SLACK,
                ..Asked::default()
            };
            let job = CompactJob::new(
                rel,
                part_id,
                &*spec,
                &*cut,
                asked,
                Inputs::new(ci, nin),
                Outputs::new(&raw mut written, nout),
                Released::new(&raw mut rel_ext, &raw mut nrel),
                &mut *res,
                &mut *mem_ptr,
                &mut *hc_ptr,
            );
            let rep = write_outputs(
                &mut PgCompact { job, online: None },
                WriteMode { slice: true, ..WriteMode::default() },
                &mut SettledRows::default(),
            )?;
            let mut result = if rep.written { SIFT_COMPACT_PAR_DONE } else { SIFT_COMPACT_PAR_UNSETTLED };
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
                if let Some(wide) = wide.as_mut() {
                    wide.release_list().append_parts(rel_ext, nrel)?;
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
        run_pg_call_out(sift_pg_base::pg::held(rel), false, || {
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
                (crate::host::bindings().crt.sift_xid_horizon_init)(hc_ptr, CFullTransactionId { value: horizon });
                let nb = (crate::host::bindings().scope.sift_f2s_bridge_needed)(rel);
                let nx = nb || sift_transform_has_preagg(sift_pg_base::pg::held(rel));
                let ins = run_pg_call_out(&*rel, ptr::null_mut(), || {
                    sift_compact_read_inputs(&*rel, id, InputSource::Spool(source, n), &mut *hc_ptr)
                });
                let iok = nx
                    && sift_transform_inline_ok(
                        &*rel,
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
                (*run).derived = (crate::host::bindings().preagg.sift_derived_list_prepare)(rel);
                (ins, nb, nx, iok, r_sum)
            })?;
            let mut ext: *mut CExtent = pg_alloc(None, size_of::<CExtent>(), false).cast();
            draft.inline_ok = inline_ok;
            let slack = if total > 0 { SIFT_PAG_BUDGET_SLACK * rows / total } else { SIFT_PAG_BUDGET_SLACK };
            let asked = Asked { action: SIFT_COMPACT_TRY_JOIN, bounds_hold: true, slack, ..Asked::default() };
            let mut job = CompactJob::new(
                &*rel,
                id,
                &*br.spec,
                &br.cut,
                asked,
                Inputs::new(in_ptr, n),
                Outputs::new(&raw mut (*run).out, &raw mut (*run).nout),
                Released::new(&raw mut ext, &raw mut next),
                &mut *res,
                &mut *mem,
                &mut *hc_ptr,
            );
            job.derived = Some(&mut (*run).derived);
            job.fold_buf = need_bridge.then_some(&mut fbuf);
            job.draft = need_xform.then_some(&mut draft);
            let mut host = PgCompact { job, online: None };
            let rep = write_outputs(&mut host, WriteMode::default(), &mut SettledRows::default())?;
            drop(host);
            let (done, gp) = (rep.written, rep.granules_preserved);
            let draft_ptr = &raw mut draft;
            let fbuf_ptr = &raw const fbuf;
            let ext_ptr = &raw mut ext;
            let next_ptr = &raw mut next;
            pg_try_void(move || {
                if done && need_xform && !(*draft_ptr).embedded && (need_bridge || (*draft_ptr).populated) {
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
                        sift_dv_extents_push(&*rel, (&raw const ci.d).cast(), ext_ptr, next_ptr);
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
/// Replaces the parts `gens` of a partition; false when it declined to, with the reason in `res`.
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
        run_pg_call_out(&*rel, false, || {
            let old = sift_f2d_current_mcxt();
            let holdoff = xact::interrupt_holdoff_count();
            let mut mem: CMemTracker = FromZeros::new_zeroed();
            let mem_ptr = &raw mut mem;
            let (root, ext) = pg_try(move || {
                sift_host_pin_heap();
                let rcx = (crate::host::bindings().crt.sift_mem_allocset_exact_create)(old, c"f2_compact".as_ptr());
                (crate::host::bindings().crt.sift_mem_init_sub)(
                    mem_ptr,
                    c"f2_compact".as_ptr(),
                    rcx,
                    true,
                    (crate::host::bindings().maint.sift_maint_worker_budget_bytes)(2, 1),
                );
                *res = sift_pg_base::zero::FromZeros::new_zeroed();
                (rcx, pg_alloc(rcx.as_ref(), size_of::<CExtent>(), false).cast::<CExtent>())
            })?;
            let mut _outer_mem = MemTrackerGuard { mcxt: Some(PgMcxtGuard::switch(root)), mem: mem_ptr };
            let (mut released, mut nreleased) = (ext, 0);
            let (mut out, mut nout) = (ptr::null_mut::<CSiftPartDesc>(), 0);
            let mut hc: CXidHorizonCache = FromZeros::new_zeroed();
            let mut fold_buf: CSiftLineageFoldBuf = FromZeros::new_zeroed();
            let mut draft: CSiftTransformDraft = FromZeros::new_zeroed();
            let mut lineage: LineagePrepared = FromZeros::new_zeroed();
            let mut held = CompactLocks::default();
            let mut fold = CompactFold::NONE;
            let target = Target { key_lo: &*key_lo.cast(), gens: opt_slice(gens, ngens.max(0) as usize), horizon };
            let asked = Asked { action, keep_level, keep_dead, ..Asked::default() };
            let plan = OnlinePlan {
                keep_dead,
                join_only: action == SIFT_COMPACT_JOIN_ONLY,
                drop_dead_only: action == SIFT_COMPACT_PURGE_DEAD,
                ..OnlinePlan::default()
            };
            let body = || {
                if !PartLock::Compact.of(&*rel, part_id).try_acquire(LockMode::EXCLUSIVE)? {
                    (*res).fail_reason = SIFT_COMPACT_FAIL_LOCK_BUSY;
                    return Ok(false);
                }
                let failed = {
                    let mut derived = DerivedView::none();
                    let _cx = PgMcxtGuard::switch(root);
                    let locks = OnlineLocks::new(&*rel, part_id as u32, &mut held);
                    let mut job = CompactJob::new(
                        &*rel,
                        part_id,
                        &*spec,
                        &cut,
                        asked,
                        Inputs::NONE,
                        Outputs::new(&raw mut out, &raw mut nout),
                        Released::new(&raw mut released, &raw mut nreleased),
                        &mut *res,
                        &mut *mem_ptr,
                        &mut hc,
                    );
                    job.derived = Some(&mut derived.0);
                    let online =
                        OnlineRun::new(target, plan, scoped, &mut fold_buf, &mut draft, &mut lineage, &mut *locks.held);
                    let mut host = PgCompact { job, online: Some(online) };
                    let failed = compact_online(&mut host);
                    fold = host.job.fold;
                    failed?.map_or(SIFT_COMPACT_FAIL_NONE, |f| f as i32)
                };
                (*res).fail_reason = failed;
                if held.committed {
                    pg_try_void(|| {
                        if !fold.is_none() {
                            sift_f2c_fold_finish(fold, true, xact::interrupt_holdoff_count());
                        }
                        let _ = (crate::host::bindings().crt.sift_mem_used)(mem_ptr);
                        (crate::host::bindings().agg.sift_col_plan_synopsis_refresh)(rel, (*rel).kind() != b'i', true);
                        (crate::host::bindings().preagg.sift_derived_request_for_base)(rel.cast());
                    })?;
                }
                Ok(failed == SIFT_COMPACT_FAIL_NONE)
            };
            let done: Result<bool, SiftError> = body();
            match done {
                Ok(done) => sift_f2c_compact_note(res, action == SIFT_COMPACT_JOIN_ONLY, done),
                Err(_) => {
                    _outer_mem.mcxt.take();
                    let _held = xact::hold_interrupts();
                    if !fold.is_none() {
                        sift_f2c_fold_finish(fold, held.committed, holdoff + 1);
                    }
                    if !held.committed {
                        sift_f2s_lineage_abort(sift_pg_base::pg::held(rel), (&raw mut lineage).cast());
                        sift_compact_release_outputs_quiet(&*rel, part_id, out.cast(), nout);
                        let loc = (*rel).locator();
                        sift_fsm_note_orphans(&loc);
                    }
                }
            }
            done
        })
    }
}
