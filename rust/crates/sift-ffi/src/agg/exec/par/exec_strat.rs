//! Parallel aggregate run coordinator (`SiftAggParRun`, `SiftAggParTopK`, two-stage,
//! radix-grouped, and ungrouped-distinct strategies)
//! (replaces `src/host_pg/agg_exec_par_exec_a.c`).

use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_host::SiftError;

use crate::agg::exec::abi::par::{
    CSiftAggParRun, CSiftAggRecHdr, CSiftAggRecSink, PG_O_RDONLY, SAGG_P_RADIX_GROUPED,
    SAGG_P_RADIX_UNGROUPED_DIST, SAGG_P_TWO_STAGE, SAGG_S_DONE, SAGG_S_LOCAL, SAGG_S_NEW,
    SAGG_S_PARTS,
};
use crate::agg::exec::par::radix::sift_radix_local_new_raw;
use crate::{
    agg::exec::abi::pg_leaves::{
        BarrierArriveAndWait, BufFileOpenFileSet, BufFileReadExact, c_try, check_interrupts,
        invariant_check, palloc, pwt_pg_entry,
    },
    pg::externs::{BufFileClose, pfree},
};

use crate::agg::exec::par::exec::*;

unsafe fn recycled(r: *mut CSiftAggParRun, l: *mut c_void) -> Result<*mut c_void, SiftError> {
    // SAFETY: recycles `l` via `local_reset` or reallocates via `local_free` + `local_new`.
    unsafe {
        let reset_fn = (*(*r).eng).local_reset.unwrap_or_else(|| unreachable!());
        if c_try(|| reset_fn(l))? {
            return Ok(l);
        }
        let free_fn = (*(*r).eng).local_free.unwrap_or_else(|| unreachable!());
        let new_fn = (*(*r).eng).local_new.unwrap_or_else(|| unreachable!());
        let env = (*(*r).eng).env;
        c_try(|| free_fn(l))?;
        c_try(|| new_fn(env, false))
    }
}

unsafe fn check_overflow_inner(r: *mut CSiftAggParRun) -> Result<(), SiftError> {
    // SAFETY: cooperatively verifies overflow across partitions when `overflow_risk` is set.
    unsafe {
        let h = &*(*r).hdr;
        if h.overflow_risk.load(Ordering::Acquire) == 0 || h.aborted.load(Ordering::Acquire) != 0 {
            return Ok(());
        }
        let new_fn = (*(*r).eng).local_new.unwrap_or_else(|| unreachable!());
        let fin_fn = (*(*r).eng).local_finish.unwrap_or_else(|| unreachable!());
        let free_fn = (*(*r).eng).local_free.unwrap_or_else(|| unreachable!());
        let env = (*(*r).eng).env;
        let mut l = c_try(|| new_fn(env, false))?;
        let n_parts = (*(*r).coord).n_parts;
        while h.aborted.load(Ordering::Acquire) == 0 {
            let part = h.overflow_next_part.fetch_add(1, Ordering::AcqRel);
            if part >= n_parts {
                break;
            }
            check_interrupts()?;
            merge_part_keep_inner(r, l, part, true)?;
            c_try(|| fin_fn(l))?;
            l = recycled(r, l)?;
        }
        c_try(|| free_fn(l))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_check_overflow(r: *mut CSiftAggParRun) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| check_overflow_inner(r));
    }
}

unsafe fn emit_parts_inner(
    r: *mut CSiftAggParRun,
    v: *mut u64,
    nl: *mut bool,
) -> Result<bool, SiftError> {
    // SAFETY: claims and emits partitions until exhausted.
    unsafe {
        loop {
            if (*r).emitting {
                if local_next_inner(r, (*r).plocal, v, nl)? {
                    (*r).stats.groups_emitted += 1;
                    (*r).tick = (*r).tick.wrapping_add(1);
                    if ((*r).tick & 1023) == 0 {
                        check_interrupts()?;
                    }
                    return Ok(true);
                }
                (*r).emitting = false;
                (*r).plocal = recycled(r, (*r).plocal)?;
            }
            let mut part = 0u32;
            if !claim_part_inner(r, &raw mut part)? {
                if !(*r).plocal.is_null() {
                    let free_fn = (*(*r).eng).local_free.unwrap_or_else(|| unreachable!());
                    let pl = (*r).plocal;
                    c_try(|| free_fn(pl))?;
                }
                (*r).plocal = ptr::null_mut();
                (*r).stage = SAGG_S_DONE;
                return Ok(false);
            }
            if (*r).plocal.is_null() {
                let new_fn = (*(*r).eng).local_new.unwrap_or_else(|| unreachable!());
                let env = (*(*r).eng).env;
                (*r).plocal = c_try(|| new_fn(env, false))?;
            }
            let presize_fn = (*(*r).eng).local_presize.unwrap_or_else(|| unreachable!());
            let fin_fn = (*(*r).eng).local_finish.unwrap_or_else(|| unreachable!());
            let est = (*(*r).coord).parts[part as usize]
                .est_rows
                .load(Ordering::Relaxed);
            let pl = (*r).plocal;
            c_try(|| presize_fn(pl, est))?;
            merge_part_keep_inner(r, pl, part, false)?;
            c_try(|| fin_fn(pl))?;
            (*r).emitting = true;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_emit_parts(
    r: *mut CSiftAggParRun,
    v: *mut u64,
    nl: *mut bool,
) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe { pwt_pg_entry(|| emit_parts_inner(r, v, nl)) }
}

unsafe fn barrier_wait(r: *mut CSiftAggParRun) -> Result<(), SiftError> {
    let ev = par_barrier_event()?;
    // SAFETY: waits on `phase_barrier` under `c_try`.
    unsafe {
        let bar = (*(*r).hdr).phase_barrier.as_mut_ptr().cast::<c_void>();
        c_try(|| {
            let _ = BarrierArriveAndWait(bar, ev);
        })
    }
}

unsafe fn settle_exports(r: *mut CSiftAggParRun) -> Result<(), SiftError> {
    // SAFETY: waits for scan export barrier and runs optional overflow check barrier.
    unsafe {
        barrier_wait(r)?;
        if (*(*r).hdr).overflow_risk.load(Ordering::Acquire) != 0 {
            check_overflow_inner(r)?;
            barrier_wait(r)?;
        }
    }
    Ok(())
}

unsafe fn grouped_body(r: *mut CSiftAggParRun) -> Result<(), SiftError> {
    // SAFETY: executes grouped-radix scan, export, finish, and barrier settle.
    unsafe {
        let scan_new = (*(*r).eng).scan_new.unwrap_or_else(|| unreachable!());
        let free_fn = (*(*r).eng).local_free.unwrap_or_else(|| unreachable!());
        let env = (*(*r).eng).env;
        (*r).local = c_try(|| scan_new(env))?;
        let c = (*r).coord;
        (*r).rl = c_try(|| sift_radix_local_new_raw(c))?.cast();
        par_scan_inner(r, radix_relief_cb)?;
        if (*(*r).hdr).aborted.load(Ordering::Acquire) != 0 {
            return Ok(());
        }
        par_export_inner(r)?;
        let loc = (*r).local;
        c_try(|| free_fn(loc))?;
        (*r).local = ptr::null_mut();
        finish_stages_inner(r)?;
        settle_exports(r)
    }
}

unsafe fn radix_next_inner(
    r: *mut CSiftAggParRun,
    v: *mut u64,
    nl: *mut bool,
) -> Result<bool, SiftError> {
    // SAFETY: advances grouped-radix state machine.
    unsafe {
        if (*r).stage == SAGG_S_NEW {
            let ovf_p = if (*(*r).eng).scan_unmatched.is_some() {
                2
            } else {
                1
            };
            let ph = par_attach_inner(r)?;
            if ph == 0 {
                par_guarded_run(r, |run| grouped_body(run))?;
            } else if ph == 1 && (*(*r).eng).scan_unmatched.is_some() {
                par_guarded_run(r, |run| settle_exports(run))?;
            } else if ph == ovf_p && (*(*r).hdr).overflow_risk.load(Ordering::Acquire) != 0 {
                par_guarded_run(r, |run| {
                    check_overflow_inner(run)?;
                    barrier_wait(run)
                })?;
            }
            par_leave_inner(r)?;
            (*r).stage = if (*(*r).hdr).aborted.load(Ordering::Acquire) == 0 {
                SAGG_S_PARTS
            } else {
                SAGG_S_DONE
            };
        }
        if (*r).stage == SAGG_S_PARTS {
            emit_parts_inner(r, v, nl)
        } else {
            Ok(false)
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_radix_next(
    r: *mut CSiftAggParRun,
    v: *mut u64,
    nl: *mut bool,
) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe { pwt_pg_entry(|| radix_next_inner(r, v, nl)) }
}

unsafe fn dist_body(r: *mut CSiftAggParRun) -> Result<(), SiftError> {
    // SAFETY: executes ungrouped-distinct scan, partition counts, and plain export.
    unsafe {
        let scan_new = (*(*r).eng).scan_new.unwrap_or_else(|| unreachable!());
        let local_new = (*(*r).eng).local_new.unwrap_or_else(|| unreachable!());
        let free_fn = (*(*r).eng).local_free.unwrap_or_else(|| unreachable!());
        let dist_cnt = (*(*r).eng)
            .local_dist_count
            .unwrap_or_else(|| unreachable!());
        let take_sums = (*(*r).eng)
            .local_take_sums
            .unwrap_or_else(|| unreachable!());
        let env = (*(*r).eng).env;
        (*r).local = c_try(|| scan_new(env))?;
        (*r).plocal = c_try(|| local_new(env, false))?;
        let c = (*r).coord;
        (*r).rl = c_try(|| sift_radix_local_new_raw(c))?.cast();
        par_scan_inner(r, radix_relief_cb)?;
        if (*(*r).hdr).aborted.load(Ordering::Acquire) != 0 {
            return Ok(());
        }
        par_export_inner(r)?;
        finish_stages_inner(r)?;
        let loc = (*r).local;
        c_try(|| free_fn(loc))?;
        (*r).local = ptr::null_mut();
        barrier_wait(r)?;
        if (*(*r).hdr).aborted.load(Ordering::Acquire) != 0 {
            return Ok(());
        }
        let mut l = c_try(|| local_new(env, false))?;
        let mut part = 0u32;
        while (*(*r).hdr).aborted.load(Ordering::Acquire) == 0
            && claim_part_inner(r, &raw mut part)?
        {
            merge_part_keep_inner(r, l, part, false)?;
            for s in 0..(*(*r).hdr).n_dist {
                let cnt = c_try(|| dist_cnt(l, s))?;
                (*(*(*r).hdr).dist_total(s)).fetch_add(cnt, Ordering::Relaxed);
            }
            let pl = (*r).plocal;
            c_try(|| take_sums(pl, l))?;
            l = recycled(r, l)?;
        }
        c_try(|| free_fn(l))?;
        if (*(*r).hdr).aborted.load(Ordering::Acquire) != 0 {
            return Ok(());
        }
        let sink = CSiftAggRecSink {
            put: Some(put_slot_cb),
            room: None,
            arg: r.cast(),
        };
        let export_fn = (*(*r).eng).local_export.unwrap_or_else(|| unreachable!());
        let pl = (*r).plocal;
        c_try(|| export_fn(pl, &raw const sink))?;
        c_try(|| free_fn(pl))?;
        (*r).plocal = ptr::null_mut();
        barrier_wait(r)
    }
}

unsafe fn dist_next_inner(
    r: *mut CSiftAggParRun,
    v: *mut u64,
    nl: *mut bool,
) -> Result<bool, SiftError> {
    // SAFETY: advances ungrouped-distinct strategy state machine.
    unsafe {
        if (*r).stage == SAGG_S_NEW {
            if par_attach_inner(r)? != 0 {
                par_leave_inner(r)?;
                (*r).stage = SAGG_S_DONE;
            } else {
                par_guarded_run(r, |run| dist_body(run))?;
                par_leave_inner(r)?;
                let h = &mut *(*r).hdr;
                if h.aborted.load(Ordering::Acquire) != 0
                    || h.final_emitter.swap(1, Ordering::AcqRel) != 0
                {
                    (*r).stage = SAGG_S_DONE;
                } else {
                    let local_new = (*(*r).eng).local_new.unwrap_or_else(|| unreachable!());
                    let local_merge = (*(*r).eng).local_merge.unwrap_or_else(|| unreachable!());
                    let set_dist = (*(*r).eng).local_set_dist.unwrap_or_else(|| unreachable!());
                    let fin_fn = (*(*r).eng).local_finish.unwrap_or_else(|| unreachable!());
                    let env = (*(*r).eng).env;
                    (*r).local = c_try(|| local_new(env, true))?;
                    let loc = (*r).local;
                    let fs = (*(*r).coord).spill_files.as_mut_ptr().cast::<c_void>();
                    for i in 0..=(u32::from(h.nworkers_planned)) {
                        let sl = (*r)
                            .hdr
                            .cast::<u8>()
                            .add(h.plain_off + (i as usize) * (h.plain_slot_bytes as usize));
                        let slen = (*sl.cast::<CSiftAggRecHdr>()).len;
                        if slen == u32::MAX {
                            let nm = std::ffi::CString::new(format!(
                                "pl{}_w{}",
                                (*(*r).coord).rescan_gen,
                                i
                            ))
                            .unwrap_or_default();
                            let mut rl = 0u32;
                            let bf =
                                c_try(|| BufFileOpenFileSet(fs, nm.as_ptr(), PG_O_RDONLY, false))?;
                            c_try(|| BufFileReadExact(bf, (&raw mut rl).cast(), 4))?;
                            let buf = palloc(rl as usize)?.cast::<u8>();
                            c_try(|| {
                                BufFileReadExact(bf, buf.cast(), rl as usize);
                                BufFileClose(bf);
                                local_merge(loc, buf);
                                pfree(buf.cast());
                            })?;
                        } else if slen != 0 {
                            c_try(|| local_merge(loc, sl))?;
                        }
                    }
                    for s in 0..h.n_dist {
                        let tot = (*h.dist_total(s)).load(Ordering::Relaxed);
                        c_try(|| set_dist(loc, s, tot))?;
                    }
                    c_try(|| fin_fn(loc))?;
                    (*r).stage = SAGG_S_LOCAL;
                }
            }
        }
        if (*r).stage == SAGG_S_LOCAL && local_next_inner(r, (*r).local, v, nl)? {
            (*r).stats.groups_emitted += 1;
            return Ok(true);
        }
        (*r).stage = SAGG_S_DONE;
        Ok(false)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_dist_next(
    r: *mut CSiftAggParRun,
    v: *mut u64,
    nl: *mut bool,
) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe { pwt_pg_entry(|| dist_next_inner(r, v, nl)) }
}

unsafe fn ts_body(r: *mut CSiftAggParRun) -> Result<(), SiftError> {
    // SAFETY: executes two-stage strategy with dynamic escalation to radix.
    unsafe {
        let local_new = (*(*r).eng).local_new.unwrap_or_else(|| unreachable!());
        let free_fn = (*(*r).eng).local_free.unwrap_or_else(|| unreachable!());
        let bound_fn = (*(*r).eng).local_bound.unwrap_or_else(|| unreachable!());
        let fin_fn = (*(*r).eng).local_finish.unwrap_or_else(|| unreachable!());
        let env = (*(*r).eng).env;
        let mut keeper = false;
        (*r).local = c_try(|| local_new(env, true))?;
        let c = (*r).coord;
        (*r).rl = c_try(|| sift_radix_local_new_raw(c))?.cast();
        par_scan_inner(r, ts_relief_cb)?;
        if (*(*r).hdr).aborted.load(Ordering::Acquire) == 0 {
            keeper = (*(*r).hdr).keeper.swap(1, Ordering::AcqRel) == 0;
            if !keeper {
                par_export_inner(r)?;
                let loc = (*r).local;
                c_try(|| free_fn(loc))?;
                (*r).local = ptr::null_mut();
                finish_stages_inner(r)?;
            }
            barrier_wait(r)?;
        }
        if (*(*r).hdr).aborted.load(Ordering::Acquire) != 0 {
            par_leave_inner(r)?;
            (*r).stage = SAGG_S_DONE;
            return Ok(());
        }
        if (*(*r).hdr).escalated.load(Ordering::Acquire) == 0 {
            par_leave_inner(r)?;
            if keeper {
                finish_stages_inner(r)?;
                let loc = (*r).local;
                c_try(|| bound_fn(loc))?;
                for p in 0..(*(*r).coord).n_parts {
                    merge_part_keep_inner(r, loc, p, false)?;
                }
                c_try(|| fin_fn(loc))?;
            }
            (*r).stage = if keeper { SAGG_S_LOCAL } else { SAGG_S_DONE };
        } else {
            if keeper {
                par_export_inner(r)?;
                let loc = (*r).local;
                c_try(|| free_fn(loc))?;
                (*r).local = ptr::null_mut();
                finish_stages_inner(r)?;
            }
            barrier_wait(r)?;
            if (*(*r).hdr).overflow_risk.load(Ordering::Acquire) != 0 {
                check_overflow_inner(r)?;
                barrier_wait(r)?;
            }
            par_leave_inner(r)?;
            (*r).stage = if (*(*r).hdr).aborted.load(Ordering::Acquire) == 0 {
                SAGG_S_PARTS
            } else {
                SAGG_S_DONE
            };
        }
    }
    Ok(())
}

unsafe fn two_stage_next_inner(
    r: *mut CSiftAggParRun,
    v: *mut u64,
    nl: *mut bool,
) -> Result<bool, SiftError> {
    // SAFETY: advances two-stage strategy state machine.
    unsafe {
        if (*r).stage == SAGG_S_NEW {
            if par_attach_inner(r)? != 0 {
                par_leave_inner(r)?;
                (*r).stage = SAGG_S_DONE;
            } else {
                par_guarded_run(r, |run| ts_body(run))?;
            }
        }
        if (*r).stage == SAGG_S_LOCAL {
            if local_next_inner(r, (*r).local, v, nl)? {
                (*r).stats.groups_emitted += 1;
                return Ok(true);
            }
            (*r).stage = SAGG_S_DONE;
            return Ok(false);
        }
        if (*r).stage == SAGG_S_PARTS {
            emit_parts_inner(r, v, nl)
        } else {
            Ok(false)
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_two_stage_next(
    r: *mut CSiftAggParRun,
    v: *mut u64,
    nl: *mut bool,
) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe { pwt_pg_entry(|| two_stage_next_inner(r, v, nl)) }
}

pub(crate) unsafe fn par_next_inner(
    r: *mut CSiftAggParRun,
    v: *mut u64,
    nl: *mut bool,
) -> Result<bool, SiftError> {
    // SAFETY: dispatches on `hdr.strategy`.
    unsafe {
        match u32::from((*(*r).hdr).strategy) {
            SAGG_P_TWO_STAGE => two_stage_next_inner(r, v, nl),
            SAGG_P_RADIX_GROUPED => radix_next_inner(r, v, nl),
            SAGG_P_RADIX_UNGROUPED_DIST => dist_next_inner(r, v, nl),
            _ => {
                invariant_check(false, "a parallel run has a parallel strategy")?;
                Ok(false)
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_par_next(
    r: *mut CSiftAggParRun,
    v: *mut u64,
    nl: *mut bool,
) -> bool {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe { pwt_pg_entry(|| par_next_inner(r, v, nl)) }
}
