use crate::abi::host_shims::sift_pwt_guard_hook;
use crate::abi::par::{
    AGGREC_PLAIN, CSiftAggParDsmHdr, CSiftAggParEngine, CSiftAggParRun, CSiftAggRecHdr,
    CSiftAggRecSink, CSiftMorsel, PG_LOG, SAGG_P_RADIX_UNGROUPED_DIST, SAGG_P_TWO_STAGE,
    SAGG_S_NEW, SIFT_AGG_PAR_DSM_MAGIC, SIFT_PAR_TWO_STAGE_MAX_GROUPS,
};
use crate::abi::pg_leaves::opaque;
use crate::abi::pg_leaves::{
    BarrierArriveAndWait, BufFileCreateFileSet, BufFileWrite, c_try, check_interrupts, elog_str,
    fast_grant, invariant_check, is_parallel_worker, mcxt_alloc0, mcxt_chunk_cx, my_proc_pid,
    palloc0, pwt_pg_entry, sift_agg_topk_run_finish, sift_agg_topk_run_new, sift_agg_topk_run_next,
    sift_par_budget_join, sift_par_budget_leave, test_phase_gate,
};
use crate::abi::spec::CSiftAggSpec;
use crate::host::sift_rs_par_share;
use crate::par::fold::sift_agg_par_local_cap;
use crate::par::radix::{
    CSiftRadixLocal, CSiftRadixSpillReader, radix_put_inner, radix_scan_part_inner,
    radix_stage_slot_inner, sift_par_next_part, sift_radix_local_abort, sift_radix_local_finish,
    sift_radix_spill_reader_free, sift_radix_spill_reader_new,
};
use crate::pg::externs::{
    BarrierAttach, BarrierDetach, BufFileClose, WaitEventExtensionNew, pfree,
};
use crate::topn::topk_run::{sift_agg_topk_run_dropped, sift_agg_topk_run_end};
use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_core::sys::runtime::shm_morsel::sift_morsel_claim;
static PAR_BARRIER_EV: AtomicU32 = AtomicU32::new(0);
thread_local! {
    static GUARDED_RUNS: RefCell<Vec<*mut CSiftAggParRun>> = const { RefCell::new(Vec::new()) };
}
/* ---- 1. SiftAggParTopK ---- */
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggParTopK {
    run: *mut crate::topn::topk_run::CSiftAggTopKRun,
    drained: bool,
}
pub unsafe fn sift_agg_par_topk_new(
    cx: *mut HostMemCtx,
    sp: *const CSiftAggSpec,
    desc: *mut sift_abi::PgTupleDesc,
) -> *mut CSiftAggParTopK {
    unsafe {
        pwt_pg_entry(|| {
            let t = mcxt_alloc0(cx, size_of::<CSiftAggParTopK>())?.cast::<CSiftAggParTopK>();
            (*t).run = sift_agg_topk_run_new(cx, sp, desc.cast())?;
            Ok(t)
        })
    }
}
pub unsafe fn sift_agg_par_topk_heap(t: *const CSiftAggParTopK) -> *mut c_void {
    unsafe { (*t).run.cast() }
}
pub unsafe fn sift_agg_par_topk_next(
    t: *mut CSiftAggParTopK,
    r: *mut CSiftAggParRun,
    v: *mut u64,
    nl: *mut bool,
) -> bool {
    unsafe {
        pwt_pg_entry(|| {
            if !(*t).drained {
                let em = par_next_inner(r, v, nl)?;
                (*t).drained = true;
                invariant_check(
                    !em,
                    "a run with a heap offers its groups there and emits none",
                )?;
                let run = (*t).run;
                sift_agg_topk_run_finish(run)?;
                par_run_publish_inner(&*r);
            }
            let run = (*t).run;
            sift_agg_topk_run_next(run, v, nl)
        })
    }
}
pub unsafe fn sift_agg_par_topk_end(t: *mut CSiftAggParTopK) {
    unsafe { sift_agg_topk_run_end((*t).run) };
}
/* ---- 2. Barrier, Budget, Lifecycle, Guard ---- */
pub fn par_barrier_event() -> Result<u32, SiftError> {
    let ev = PAR_BARRIER_EV.load(Ordering::Relaxed);
    if ev != 0 {
        return Ok(ev);
    }
    let created = unsafe { c_try(|| WaitEventExtensionNew(c"SiftAggParBarrier".as_ptr())) }?;
    PAR_BARRIER_EV.store(created, Ordering::Relaxed);
    Ok(created)
}
pub unsafe extern "C" fn sift_agg_par_worker_budget(hdr: *const CSiftAggParDsmHdr) -> u64 {
    unsafe {
        pwt_pg_entry(|| {
            let val = fast_grant(opaque(&raw const (*hdr).mem_budget));
            invariant_check(val != 0, "the aggregate layout admits every participant")?;
            Ok(val)
        })
    }
}
pub unsafe extern "C" fn sift_agg_par_share(hdr: *const CSiftAggParDsmHdr) -> u64 {
    unsafe {
        let h = &*hdr;
        let c = &*hdr
            .byte_add(h.coord_off)
            .cast::<crate::abi::par::CSiftParCoord>();
        sift_rs_par_share(
            h.mem_budget.slot_bytes,
            c.stage_cap,
            c.n_parts,
            u32::from(h.strategy) == SAGG_P_RADIX_UNGROUPED_DIST,
        )
    }
}
pub unsafe extern "C" fn sift_agg_par_run_new(
    hdr: *mut CSiftAggParDsmHdr,
    eng: *const CSiftAggParEngine,
    topk: *mut c_void,
) -> *mut CSiftAggParRun {
    unsafe {
        pwt_pg_entry(|| {
            let r = palloc0(size_of::<CSiftAggParRun>())?.cast::<CSiftAggParRun>();
            invariant_check(
                (*hdr).magic == SIFT_AGG_PAR_DSM_MAGIC,
                "the shared block of the parallel aggregate is initialized",
            )?;
            (*r).hdr = hdr;
            (*r).coord = (*hdr).coord();
            (*r).eng = eng;
            (*r).topk = topk;
            (*r).stage = SAGG_S_NEW;
            (*r).export_cap = sift_agg_par_share(hdr);
            #[cfg(feature = "testing")]
            {
                (*r).dict_stats0 = crate::abi::pg_leaves::sift_exec_dict_stats;
            }
            Ok(r)
        })
    }
}
pub unsafe fn local_next_inner(
    r: *mut CSiftAggParRun,
    local: *mut c_void,
    v: *mut u64,
    nl: *mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        if (*r).topk.is_null() {
            let f = sift_pg_base::guard::require_cb((*(*r).eng).local_next, "local_next")?;
            c_try(|| f(local, v, nl))
        } else {
            let f = sift_pg_base::guard::require_cb((*(*r).eng).local_offer, "local_offer")?;
            let tk = (*r).topk;
            c_try(|| f(local, tk))?;
            Ok(false)
        }
    }
}
pub unsafe fn par_attach_inner(r: *mut CSiftAggParRun) -> Result<i32, SiftError> {
    unsafe {
        let h = &mut *(*r).hdr;
        let pid = h.next_pid.fetch_add(1, Ordering::AcqRel);
        (*r).pid = pid as i32;
        invariant_check(
            pid <= u32::from(h.nworkers_planned),
            "parallel aggregate participant index fits the shared block",
        )?;
        (*r).generation = h.mem_budget.generation;
        let mb: *mut u8 = (&raw mut h.mem_budget).cast();
        let gen_v = (*r).generation;
        (*r).admitted = c_try(|| sift_par_budget_join(mb.cast(), gen_v))?;
        invariant_check(
            (*r).admitted,
            "a parallel aggregate participant takes an unclaimed reservation",
        )?;
        let bar = h
            .phase_barrier
            .as_mut_ptr()
            .cast::<sift_abi::handles::Barrier>();
        let phase = c_try(|| BarrierAttach(bar))?;
        (*r).attached = true;
        Ok(phase)
    }
}
pub unsafe fn par_leave_inner(r: *mut CSiftAggParRun) -> Result<(), SiftError> {
    unsafe {
        if !(*r).attached {
            return Ok(());
        }
        (*r).attached = false;
        let bar = (*(*r).hdr)
            .phase_barrier
            .as_mut_ptr()
            .cast::<sift_abi::handles::Barrier>();
        c_try(|| {
            let _ = BarrierDetach(bar);
        })
    }
}
pub unsafe fn release_slot_inner(r: *mut CSiftAggParRun) -> Result<(), SiftError> {
    unsafe {
        if (*r).admitted {
            let mb: *mut u8 = (&raw mut (*(*r).hdr).mem_budget).cast();
            let gen_v = (*r).generation;
            let rel = c_try(|| sift_par_budget_leave(mb.cast(), gen_v))?;
            invariant_check(
                rel,
                "the participant releases its reservation in the same generation",
            )?;
            (*r).admitted = false;
        }
    }
    Ok(())
}
unsafe extern "C" fn guarded_abort_cb() {
    GUARDED_RUNS.with(|cell| {
        let mut stack = cell.borrow_mut();
        while let Some(r) = stack.pop() {
            if !r.is_null() {
                unsafe {
                    (*(*r).hdr).aborted.store(1, Ordering::Release);
                    let _ = par_leave_inner(r);
                    let _ = release_slot_inner(r);
                }
            }
        }
    });
}
pub unsafe fn par_guarded_run<F: FnOnce(*mut CSiftAggParRun) -> Result<(), SiftError>>(
    r: *mut CSiftAggParRun,
    body: F,
) -> Result<(), SiftError> {
    unsafe {
        c_try(|| sift_pwt_guard_hook(Some(guarded_abort_cb)))?;
        GUARDED_RUNS.with(|cell| cell.borrow_mut().push(r));
        let res = body(r);
        GUARDED_RUNS.with(|cell| {
            let _ = cell.borrow_mut().pop();
        });
        if res.is_err() {
            (*(*r).hdr).aborted.store(1, Ordering::Release);
            let _ = par_leave_inner(r);
            let _ = release_slot_inner(r);
        }
        res
    }
}
/* ---- 3. Scan, Export, Merge, Overflow, Strategies ---- */
unsafe extern "C" fn put_record_cb(arg: *mut c_void, rec: *const u8, len: u32) {
    unsafe {
        pwt_pg_entry(|| {
            let r = arg.cast::<CSiftAggParRun>();
            let h = &*rec.cast::<CSiftAggRecHdr>();
            if u32::from((*(*r).hdr).strategy) == SAGG_P_RADIX_UNGROUPED_DIST
                && (h.flags & AGGREC_PLAIN) != 0
            {
                let f = sift_pg_base::guard::require_cb((*(*r).eng).local_merge, "local_merge")?;
                let pl = (*r).plocal;
                return c_try(|| f(pl, rec));
            }
            let bytes = crate::guard::opt_slice(rec, len as usize);
            radix_put_inner((*r).rl.cast(), h.hash64, bytes)?;
            (*r).ring_recs += 1;
            (*r).ring_bytes += u64::from(len);
            Ok(())
        });
    }
}
unsafe extern "C" fn room_record_cb(arg: *mut c_void, hash: u64, len: u32) -> *mut u8 {
    unsafe {
        pwt_pg_entry(|| {
            let r = arg.cast::<CSiftAggParRun>();
            let rec = radix_stage_slot_inner((*r).rl.cast(), hash, len)?;
            if !rec.is_null() {
                (*r).ring_recs += 1;
                (*r).ring_bytes += u64::from(len);
            }
            Ok(rec)
        })
    }
}
pub unsafe fn par_scan_inner(
    r: *mut CSiftAggParRun,
    relief: unsafe extern "C" fn(*mut c_void),
) -> Result<(), SiftError> {
    unsafe {
        let mq = (*(*r).hdr).morsels();
        let mut m = CSiftMorsel::default();
        let hook = sift_pg_base::guard::require_cb((*(*r).eng).scan_hook, "scan_hook")?;
        let env = (*(*r).eng).env;
        c_try(|| hook(env, Some(relief), Some(put_record_cb), r.cast()))?;
        #[cfg(feature = "testing")]
        if test_phase_gate() != 0 {
            c_try(|| crate::abi::pg_leaves::sift_agg_test_checkpoint(r, false))?;
        }
        let scan_morsel = sift_pg_base::guard::require_cb((*(*r).eng).scan_morsel, "scan_morsel")?;
        while sift_morsel_claim(mq.cast(), (*r).pid as u32, (&raw mut m).cast()) {
            check_interrupts()?;
            if (*(*r).hdr).aborted.load(Ordering::Acquire) != 0 {
                return Ok(());
            }
            #[cfg(feature = "testing")]
            c_try(|| crate::abi::pg_leaves::sift_agg_test_item_gate())?;
            if (*(*r).hdr).aborted.load(Ordering::Acquire) != 0 {
                return Ok(());
            }
            let loc = (*r).local;
            let stp = &raw mut (*r).stats;
            c_try(|| scan_morsel(loc, &raw const m, stp))?;
            if m.stolen {
                (*r).stats.morsels_stolen += 1;
            }
            if test_phase_gate() != 0 {
                let start = *(*mq).part_start.as_ptr().add(m.part as usize) + m.first;
                elog_str(
                    PG_LOG,
                    &format!(
                        "ADMIT {} {} claim start={} n={}",
                        test_phase_gate(),
                        my_proc_pid(),
                        start,
                        m.n
                    ),
                )?;
            }
            c_try(|| relief(r.cast()))?;
        }
        if let Some(unm) = (*(*r).eng).scan_unmatched
            && (*(*r).hdr).aborted.load(Ordering::Acquire) == 0
        {
            let ev = par_barrier_event()?;
            let bar = (*(*r).hdr)
                .phase_barrier
                .as_mut_ptr()
                .cast::<sift_abi::handles::Barrier>();
            let elected = c_try(|| BarrierArriveAndWait(bar, ev))?;
            if elected && (*(*r).hdr).aborted.load(Ordering::Acquire) == 0 {
                let loc = (*r).local;
                c_try(|| unm(loc))?;
            }
        }
        #[cfg(feature = "testing")]
        if test_phase_gate() != 0 {
            c_try(|| crate::abi::pg_leaves::sift_agg_test_checkpoint(r, true))?;
        }
    }
    Ok(())
}
pub unsafe fn sift_agg_par_scan(r: *mut CSiftAggParRun, relief: unsafe extern "C" fn(*mut c_void)) {
    unsafe { pwt_pg_entry(|| par_scan_inner(r, relief)) };
}
pub unsafe fn par_export_inner(r: *mut CSiftAggParRun) -> Result<(), SiftError> {
    unsafe {
        let sink = CSiftAggRecSink {
            put: Some(put_record_cb),
            room: Some(room_record_cb),
            arg: r.cast(),
        };
        let before = (*r).ring_recs;
        let export_fn = sift_pg_base::guard::require_cb((*(*r).eng).local_export, "local_export")?;
        let loc = (*r).local;
        c_try(|| export_fn(loc, &raw const sink))?;
        if test_phase_gate() != 0 {
            elog_str(
                PG_LOG,
                &format!(
                    "ADMIT {} {} export groups={}",
                    test_phase_gate(),
                    my_proc_pid(),
                    (*r).ring_recs - before
                ),
            )?;
        }
        if u32::from((*(*r).hdr).strategy) == SAGG_P_TWO_STAGE
            && crate::par::radix::sift_par_coord_spilled((*r).coord)
        {
            (*(*r).hdr).escalated.store(1, Ordering::Release);
        }
    }
    Ok(())
}
pub unsafe fn sift_agg_par_export(r: *mut CSiftAggParRun) {
    unsafe { pwt_pg_entry(|| par_export_inner(r)) };
}
pub unsafe extern "C" fn put_slot_cb(arg: *mut c_void, rec: *const u8, len: u32) {
    unsafe {
        pwt_pg_entry(|| {
            let r = arg.cast::<CSiftAggParRun>();
            let h = (*r).hdr;
            let slot = h
                .cast::<u8>()
                .add((*h).plain_off + ((*r).pid as usize) * ((*h).plain_slot_bytes as usize));
            invariant_check(
                (*rec.cast::<CSiftAggRecHdr>()).len == len,
                "the state of an ungrouped aggregate matches its header length",
            )?;
            if len <= (*h).plain_slot_bytes {
                sift_pg_base::guard::copy_opt(rec, slot, len as usize);
                return Ok(());
            }
            let name = std::ffi::CString::new(format!(
                "pl{}_w{}",
                (*(*r).coord).rescan_gen,
                (*r).pid as u32
            ))
            .unwrap_or_default();
            let fs = (*(*r).coord)
                .spill_files
                .as_mut_ptr()
                .cast::<sift_abi::handles::FileSet>();
            c_try(|| {
                let bf = BufFileCreateFileSet(fs, name.as_ptr());
                BufFileWrite(bf, (&raw const len).cast(), 4);
                BufFileWrite(bf, rec.cast(), len as usize);
                BufFileClose(bf);
            })?;
            (*slot.cast::<CSiftAggRecHdr>()).len = u32::MAX;
            Ok(())
        });
    }
}
#[repr(C)]
struct MergeArg {
    eng: *const CSiftAggParEngine,
    into: *mut c_void,
}
unsafe extern "C" fn merge_blk_cb(arg: *mut c_void, blk: *const u8, len: u32) {
    unsafe {
        pwt_pg_entry(|| {
            let m = &*arg.cast::<MergeArg>();
            let f =
                sift_pg_base::guard::require_cb((*m.eng).local_merge_block, "local_merge_block")?;
            c_try(|| f(m.into, blk, len))?;
            check_interrupts()
        });
    }
}
pub unsafe fn merge_part_keep_inner(
    r: *mut CSiftAggParRun,
    into: *mut c_void,
    part: u32,
    keep: bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut m = MergeArg {
            eng: (*r).eng,
            into,
        };
        if (*r).spill_reader.is_null() {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt_chunk_cx(r.cast()));
            let sr = c_try(|| sift_radix_spill_reader_new());
            drop(_old_mcxt);
            (*r).spill_reader = sr?.cast();
        }
        radix_scan_part_inner(
            (*r).coord,
            (*r).spill_reader.cast(),
            part,
            keep,
            merge_blk_cb,
            (&raw mut m).cast(),
        )?;
        if test_phase_gate() != 0 {
            elog_str(
                PG_LOG,
                &format!(
                    "ADMIT {} {} merge part={} keep={}",
                    test_phase_gate(),
                    my_proc_pid(),
                    part,
                    i32::from(keep)
                ),
            )?;
        }
    }
    Ok(())
}
pub unsafe fn claim_part_inner(r: *mut CSiftAggParRun, part: *mut u32) -> Result<bool, SiftError> {
    check_interrupts()?;
    unsafe {
        if !sift_par_next_part((*r).coord, part) {
            return Ok(false);
        }
        (*r).stats.radix_parts_claimed += 1;
    }
    Ok(true)
}
pub unsafe fn finish_stages_inner(r: *mut CSiftAggParRun) -> Result<(), SiftError> {
    unsafe {
        let rl = (*r).rl.cast::<CSiftRadixLocal>();
        (*r).rl = ptr::null_mut();
        c_try(|| sift_radix_local_finish(rl))?;
        if test_phase_gate() != 0 {
            elog_str(
                PG_LOG,
                &format!(
                    "ADMIT {} {} writer_end recs={} payload={}",
                    test_phase_gate(),
                    my_proc_pid(),
                    (*r).ring_recs,
                    (*r).ring_bytes
                ),
            )?;
        }
        (*(*r).hdr)
            .ring
            .total_recs
            .fetch_add((*r).ring_recs, Ordering::Relaxed);
        (*(*r).hdr)
            .ring
            .total_bytes
            .fetch_add((*r).ring_bytes, Ordering::Relaxed);
        (*r).ring_recs = 0;
        (*r).ring_bytes = 0;
    }
    Ok(())
}
pub unsafe fn sift_agg_par_finish_stages(r: *mut CSiftAggParRun) {
    unsafe { pwt_pg_entry(|| finish_stages_inner(r)) };
}
pub unsafe fn par_run_publish_inner(r: &CSiftAggParRun) {
    unsafe {
        if r.stage == SAGG_S_NEW {
            return;
        }
        let st = (*r.hdr).stats(r.pid);
        *st = r.stats;
        (*st).topk_dropped = if !r.topk.is_null() {
            sift_agg_topk_run_dropped(r.topk.cast())
        } else {
            0
        };
        (*st).workers = u64::from(is_parallel_worker());
        #[cfg(feature = "testing")]
        if is_parallel_worker() {
            let cur = crate::abi::pg_leaves::sift_exec_dict_stats;
            let z = r.dict_stats0;
            (*st).dict_code_u32_decodes = cur.code_u32_decodes - z.code_u32_decodes;
            (*st).dict_code_i64_temps = cur.code_i64_temps - z.code_i64_temps;
            (*st).dict_str_view_allocs = cur.str_view_allocs - z.str_view_allocs;
            (*st).dict_group_batches = cur.group_batches - z.group_batches;
            (*st).dict_dist_batches = cur.dist_batches - z.dist_batches;
            (*st).dict_shared_batches = cur.shared_batches - z.shared_batches;
        }
    }
}
pub unsafe extern "C" fn sift_agg_par_run_end(r: *mut CSiftAggParRun) {
    unsafe {
        pwt_pg_entry(|| {
            if !(*r).spill_reader.is_null() {
                let sr = (*r).spill_reader.cast::<CSiftRadixSpillReader>();
                (*r).spill_reader = ptr::null_mut();
                c_try(|| sift_radix_spill_reader_free(sr))?;
            }
            if (*r).attached {
                (*(*r).hdr).aborted.store(1, Ordering::Release);
            }
            par_leave_inner(r)?;
            let free_fn = sift_pg_base::guard::require_cb((*(*r).eng).local_free, "local_free")?;
            for loc in [(*r).local, (*r).plocal] {
                if !loc.is_null() {
                    c_try(|| free_fn(loc))?;
                }
            }
            if !(*r).rl.is_null() {
                let rl = (*r).rl.cast::<CSiftRadixLocal>();
                c_try(|| sift_radix_local_abort(rl))?;
            }
            release_slot_inner(r)?;
            par_run_publish_inner(&*r);
            if test_phase_gate() != 0 {
                elog_str(
                    PG_LOG,
                    &format!(
                        "ADMIT {} {} end slot={} rows={} groups={} parts={}",
                        test_phase_gate(),
                        my_proc_pid(),
                        (*r).pid,
                        (*r).stats.rows_scanned,
                        (*r).stats.groups_emitted,
                        (*r).stats.radix_parts_claimed
                    ),
                )?;
            }
            c_try(|| pfree(r.cast()))
        });
    }
}
pub unsafe extern "C" fn radix_relief_cb(arg: *mut c_void) {
    unsafe {
        pwt_pg_entry(|| {
            let r = arg.cast::<CSiftAggParRun>();
            let load_fn = sift_pg_base::guard::require_cb((*(*r).eng).local_load, "local_load")?;
            let loc = (*r).local;
            let load = c_try(|| load_fn(loc))?;
            if load >= sift_agg_par_local_cap((*(*r).eng).env.cast(), (*r).export_cap) {
                par_export_inner(r)?;
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn ts_relief_cb(arg: *mut c_void) {
    unsafe {
        pwt_pg_entry(|| {
            let r = arg.cast::<CSiftAggParRun>();
            let load_fn = sift_pg_base::guard::require_cb((*(*r).eng).local_load, "local_load")?;
            let grp_fn = sift_pg_base::guard::require_cb((*(*r).eng).local_groups, "local_groups")?;
            let loc = (*r).local;
            let load = c_try(|| load_fn(loc))?;
            let grps = c_try(|| grp_fn(loc))?;
            let nw = u32::from((*(*r).hdr).nworkers_planned);
            let ts_cap = SIFT_PAR_TWO_STAGE_MAX_GROUPS.min(262_144 / nw.max(1));
            if load < sift_agg_par_local_cap((*(*r).eng).env.cast(), (*r).export_cap)
                && grps < u64::from(ts_cap)
            {
                return Ok(());
            }
            (*(*r).hdr).escalated.store(1, Ordering::Release);
            par_export_inner(r)
        });
    }
}
pub use crate::par::exec_strat::*;
