use crate::f2::storage::abi::base::{CExtent, CGranuleDesc, sift_f2d_current_mcxt};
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
    CSiftCompactBatch, CSiftCompactChunk, CSiftCompactIn, pg_try, pg_try_void, run_pg_call_out, sift_f2c_compact_visit,
};
use crate::storage::compact::runner::xform_lineage_api::sift_transform_inline_ok;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_compact::sink::SettledRows;
use sift_f2_compact::write_outputs::{OnlinePlan, WriteMode, compact_online, write_outputs};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::mem::{alloc_typed, alloc_typed_in, context_ptr};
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
pub(crate) unsafe fn sift_f2s_lineage_abort(rel: &HostRel, lineage: &mut LineagePrepared) {
    unsafe { (crate::host::bindings().scope.sift_f2s_lineage_abort)(rel.as_ptr(), ptr::from_mut(lineage).cast()) };
}
use crate::f2::storage::compact::runner::f2cv_op::{sift_f2c_compact_note, sift_transform_has_preagg};
use crate::storage::compact::runner::rust_deps::{
    sift_fsm_note_orphans, sift_manifest_batch_expect, sift_manifest_batch_put, sift_manifest_batch_retire,
};
pub(super) unsafe fn compact_memory(parent: &sift_abi::HostMemCtx, participants: c_int) -> CMemTracker {
    let host = crate::host::bindings();
    let name = c"f2_compact";
    unsafe {
        let cx = (host.crt.sift_mem_allocset_exact_create)(parent.as_ptr(), name.as_ptr());
        let budget = (host.maint.sift_maint_worker_budget_bytes)(2 * participants, 1);
        (host.crt.maintenance_tracker)(name, sift_pg_base::pg::context(cx), budget)
    }
}

struct MemTrackerGuard<'a> {
    mcxt: Option<sift_pg_base::pg::PgMcxtGuard>,
    mem: &'a mut CMemTracker,
}
impl Drop for MemTrackerGuard<'_> {
    fn drop(&mut self) {
        self.mcxt.take();
        unsafe {
            (crate::host::bindings().crt.sift_mem_end)(self.mem);
        }
    }
}

pub(super) struct CompactSlice<'a> {
    pub part: &'a CSiftPartDesc,
    pub dir: &'a [CGranuleDesc],
    pub rows: &'a [u16],
    pub lo: u32,
    pub hi: u32,
}

pub(super) unsafe fn sift_compact_write_slice<'a>(
    rel: &HostRel,
    part_id: u64,
    spec: &CSiftPartSpec,
    in_slices: impl ExactSizeIterator<Item = CompactSlice<'a>>,
    cut: &CSiftCompactCut,
    bounds_hold: bool,
    horizon: u64,
    nparticipants: c_int,
    res: &mut CSiftCompactResult,
    wide: &mut SiftExtVec,
    out: &mut [core::mem::MaybeUninit<CSiftPartDesc>],
    nout: &mut c_int,
) -> c_int {
    unsafe {
        run_pg_call_out(rel, SIFT_COMPACT_PAR_OFF, || {
            sift_f2c_compact_visit(38);
            let old = sift_pg_base::pg::context(sift_f2d_current_mcxt());
            let mut hc: CXidHorizonCache = FromZeros::new_zeroed();

            let hc_ptr = &raw mut hc;
            let nin = in_slices.len() as c_int;
            let (mut mem, rel_ext_init, ci) = pg_try(|| {
                sift_host_pin_heap();
                let mem = compact_memory(old, nparticipants);
                let cx = mem.root_cx;
                *res = sift_pg_base::zero::FromZeros::new_zeroed();
                (crate::host::bindings().crt.sift_xid_horizon_init)(hc_ptr, CFullTransactionId { value: horizon });
                let re = callback_result(alloc_typed_in::<CExtent>(context_ptr(cx.as_ref()), 1, false));
                let ci = callback_result(alloc_typed_in::<CSiftCompactIn>(
                    context_ptr(cx.as_ref()),
                    nin.max(1) as usize,
                    true,
                ));
                (mem, re, ci)
            })?;
            let mut _guard =
                MemTrackerGuard { mcxt: Some(sift_pg_base::pg::PgMcxtGuard::switch(mem.root_cx)), mem: &mut mem };
            for (i, sl) in in_slices.enumerate() {
                let dst = &mut *ci.add(i);
                dst.d = *sl.part;
                dst.dir = sl.dir.as_ptr().cast_mut();
                dst.ngranules = sl.dir.len() as u32;
                dst.g_lo = sl.lo;
                dst.g_hi = sl.hi;
                dst.share = true;
                dst.dead = sift_compact_bits_of(&*rel.as_ptr(), &dst.d, sl.rows, &mut *hc_ptr)?;
            }
            let mut released = Released { ext: rel_ext_init, ..Default::default() };
            let mut written = Outputs::new();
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
                spec,
                cut,
                asked,
                Inputs::new(sift_pg_base::guard::opt_slice_mut(ci, nin as usize)),
                &mut written,
                &mut released,
                res,
                _guard.mem,
                &mut *hc_ptr,
            );
            let rep = write_outputs(
                &mut PgCompact { job, online: None },
                WriteMode { slice: true, ..WriteMode::default() },
                &mut SettledRows::default(),
            )?;
            let mut result = if rep.written { SIFT_COMPACT_PAR_DONE } else { SIFT_COMPACT_PAR_UNSETTLED };
            if written.len() > out.len() {
                pg_try_void(|| sift_compact_release_outputs(rel, part_id, &mut written))?;
                written.clear();
                result = SIFT_COMPACT_PAR_OFF;
            }
            *nout = written.len() as c_int;
            for (slot, part) in out.iter_mut().zip(written) {
                slot.write(part);
            }
            _guard.mcxt.take();
            if result == SIFT_COMPACT_PAR_DONE {
                wide.release_list().drain(released.release_list())?;
            }
            Ok(result)
        })
    }
}
pub unsafe fn sift_compact_batch_write(
    b: &mut CSiftCompactBatch,
    source: &sift_abi::handles::SiftSpool,
    n: c_int,
    mem: &mut CMemTracker,
    run: &mut CSiftCompactChunk,
    res: &mut CSiftCompactResult,
) -> bool {
    unsafe {
        let rel = b.rel;
        run_pg_call_out(sift_pg_base::pg::held(rel), false, || {
            sift_f2c_compact_visit(39);
            let br = &*b;
            let entry = &*br.entry;
            let id = entry.part_id;
            let total = entry.total_rows.saturating_sub(entry.total_dead);
            let mut hc: CXidHorizonCache = FromZeros::new_zeroed();
            let hc_ptr = &raw mut hc;

            let mut draft: CSiftTransformDraft = FromZeros::new_zeroed();
            let mut fbuf: CSiftLineageFoldBuf = FromZeros::new_zeroed();
            fbuf.cx = sift_f2d_current_mcxt();
            let horizon = br.horizon;
            let (records, need_bridge, need_xform, inline_ok, rows) = pg_try(|| {
                (crate::host::bindings().crt.sift_xid_horizon_init)(hc_ptr, CFullTransactionId { value: horizon });
                let nb = (crate::host::bindings().scope.sift_f2s_bridge_needed)(rel);
                let nx = nb || sift_transform_has_preagg(&*rel);
                let records = run_pg_call_out(&*rel, &mut [][..], || {
                    sift_compact_read_inputs(&*rel, id, InputSource::Spool(source, n), &mut *hc_ptr)
                });
                let iok = nx && sift_transform_inline_ok(&*rel, nb, records.iter().map(|i| &i.d));
                let r_sum: u64 = records.iter().map(|i| i.d.nrows.saturating_sub(i.d.ndead)).sum();
                run.derived = (crate::host::bindings().preagg.sift_derived_list_prepare)(rel);
                (records, nb, nx, iok, r_sum)
            })?;
            let mut released =
                Released { ext: callback_result(alloc_typed::<CExtent>(1, false)), ..Default::default() };
            draft.inline_ok = inline_ok;
            let slack = if total > 0 { SIFT_PAG_BUDGET_SLACK * rows / total } else { SIFT_PAG_BUDGET_SLACK };
            let asked = Asked { action: SIFT_COMPACT_TRY_JOIN, bounds_hold: true, slack, ..Asked::default() };
            let mut job = CompactJob::new(
                &*rel,
                id,
                &*br.spec,
                &br.cut,
                asked,
                Inputs::new(records),
                &mut run.out,
                &mut released,
                res,
                mem,
                &mut *hc_ptr,
            );
            job.derived = Some(&mut run.derived);
            job.fold_buf = need_bridge.then_some(&mut fbuf);
            job.draft = need_xform.then_some(&mut draft);
            let mut host = PgCompact { job, online: None };
            let rep = write_outputs(&mut host, WriteMode::default(), &mut SettledRows::default())?;
            drop(host);
            let (done, gp) = (rep.written, rep.granules_preserved);
            let draft_ptr = &raw mut draft;
            let fbuf_ptr = &raw const fbuf;
            let ext_ptr = &raw mut released.ext;
            let next_ptr = &raw mut released.n;
            pg_try_void(|| {
                if done && need_xform && !(*draft_ptr).embedded && (need_bridge || (*draft_ptr).populated) {
                    sift_compact_batch_record_xform(
                        &mut *b,
                        &mut *draft_ptr,
                        records,
                        &run.out,
                        gp,
                        res.dead_dropped,
                        res.aborted_dropped,
                        need_bridge.then_some(&*fbuf_ptr),
                    );
                }
                for ci in records.iter() {
                    if !done {
                        sift_manifest_batch_put(&mut *b.list.cast(), &*ptr::from_ref(&ci.d).cast());
                    } else {
                        sift_manifest_batch_expect(
                            &mut *b.list.cast(),
                            &*ptr::from_ref(&ci.d).cast(),
                            ci.dead.stream_len,
                        );
                        sift_dv_extents_push(&*rel, &*(&raw const ci.d).cast(), released.release_list());
                    }
                }
                if done {
                    sift_manifest_batch_retire(
                        &mut *b.list.cast(),
                        sift_pg_base::guard::opt_slice(*ext_ptr, (*next_ptr).max(0) as usize),
                    );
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
            let old = sift_pg_base::pg::context(sift_f2d_current_mcxt());
            let holdoff = xact::interrupt_holdoff_count();

            let (mut mem, ext) = pg_try(|| {
                sift_host_pin_heap();
                let mem = compact_memory(old, 1);
                *res = sift_pg_base::zero::FromZeros::new_zeroed();
                let ext = callback_result(alloc_typed_in::<CExtent>(context_ptr(mem.root_cx.as_ref()), 1, false));
                (mem, ext)
            })?;
            let root = mem.root_cx;
            let mut _outer_mem = MemTrackerGuard { mcxt: Some(PgMcxtGuard::switch(root)), mem: &mut mem };
            let mut released = Released { ext, ..Default::default() };
            let mut out = Outputs::new();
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
                        Inputs::empty(),
                        &mut out,
                        &mut released,
                        &mut *res,
                        _outer_mem.mem,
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
                        let _ = (crate::host::bindings().crt.sift_mem_used)(_outer_mem.mem);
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
                        sift_f2s_lineage_abort(sift_pg_base::pg::held(rel), &mut lineage);
                        sift_compact_release_outputs_quiet(&*rel, part_id, &mut out);
                        let loc = (*rel).locator();
                        sift_fsm_note_orphans(&loc);
                    }
                }
            }
            done
        })
    }
}
