pub mod tail;
pub use self::tail::{
    SiftR3StageAddBatchArgs, sift_r3_stage_add_batch, sift_r3_stage_cancel_tid, sift_r3_stage_dead,
    sift_r3_stage_delete, sift_r3_stage_delete_spec_abort, sift_r3_stage_delete_update, sift_r3_stage_find_insert,
    sift_r3_stage_flush, sift_r3_stage_flush_all, sift_r3_stage_flush_host_pending, sift_r3_stage_flush_with_deletes,
    sift_r3_stage_holds_in, sift_r3_stage_rows_among, sift_r3_stage_stream_dead,
};
use super::*;
use core::ffi::c_void;
use sift_host::pg_consts::{
    SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB, XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PARALLEL_ABORT,
    XACT_EVENT_PARALLEL_COMMIT, XACT_EVENT_PRE_COMMIT, XACT_EVENT_PRE_PREPARE, XACT_EVENT_PREPARE,
};
use sift_pg_base::pg::frame::global as pg_global;
pub unsafe extern "C" fn sift_stage_epoch() -> u64 {
    STAGE_EPOCH.load(Ordering::Relaxed)
}
pub unsafe extern "C" fn sift_part_spec_stamp(spec: *mut sift_abi::handles::SiftAggSpec) {
    let g = SPEC_LAST_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    unsafe { (*spec.cast::<sift_pg_base::abi::CSiftPartSpec>()).r#gen = g };
}
pub use crate::storage::l0::ops::stage::sift_r3_stg_bulk_budget as sift_stage_bulk_budget;
pub unsafe fn sift_stage_host_dropped(st: *mut CTxnStage, bytes: u64) {
    unsafe { host_mem_set(&mut *st, bytes) };
}
pub unsafe fn sift_stage_set_bulk(st: *mut CTxnStage, flush_rows: u32, budget_bytes: u64) {
    unsafe { ((*st).bulk_rows, (*st).bulk_budget) = (flush_rows, budget_bytes) };
}
pub unsafe fn sift_stage_peek(rel: *mut HostRel) -> *const CTxnStage {
    unsafe { stage_of(&*rel) }
}
pub unsafe extern "C" fn sift_stage_rows(rel: *mut HostRel) -> u64 {
    unsafe { stage_of(&*rel).as_ref().map_or(0, |st| st.rows.len() as u64) }
}
pub unsafe extern "C" fn sift_stage_has_pending(rel: *mut HostRel) -> bool {
    unsafe { stage_of(&*rel).as_ref().is_some_and(|st| stage_holds(st)) }
}
/// Writes what all stages hold back, before the transaction ends.
unsafe fn write_all_at_end() -> Result<(), SiftError> {
    for st in stages() {
        // SAFETY: the stages live until the end of the transaction.
        unsafe {
            let drain = || sift_r3_stage_drain_updates(None, &mut *st);
            if stage_holds(&*st) {
                with_stage_rel(st, |rel| flush_rows_and_deletes_impl(rel, &mut *st, true, true), drain)?;
            } else {
                drain()?;
            }
        }
    }
    Ok(())
}
unsafe fn on_xact_event(event: c_int) -> Result<(), SiftError> {
    match event {
        XACT_EVENT_PRE_COMMIT | XACT_EVENT_PRE_PREPARE => {
            push_transaction_snapshot()?;
            // SAFETY: the transaction still runs.
            let written = unsafe { write_all_at_end() };
            return pop_snapshot().and(written);
        }
        XACT_EVENT_ABORT | XACT_EVENT_PARALLEL_ABORT => {
            for st in stages() {
                // SAFETY: the stage lives until its context goes, after this call.
                unsafe {
                    if (*st).rows.parts().iter().any(|part| has_wide(&part.rows)) {
                        sift_fsm_note_orphans(&(*st).locator);
                    }
                }
            }
        }
        XACT_EVENT_COMMIT | XACT_EVENT_PREPARE | XACT_EVENT_PARALLEL_COMMIT => {}
        _ => return Ok(()),
    }
    // SAFETY: as above.
    stages().into_iter().for_each(|st| unsafe { host_mem_set(&mut *st, 0) });
    STAGES.with(|c| c.borrow_mut().clear());
    updates::reset_pool();
    STAGE_EPOCH.fetch_add(1, Ordering::Relaxed);
    Ok(())
}
unsafe fn on_sub_end(is_commit: bool, sub: u32, parent: u32) -> Result<(), SiftError> {
    // SAFETY: the stages live until the end of the transaction.
    unsafe {
        for st in stages() {
            if (*st).sub_max >= sub {
                note_sub_scan();
                let staged = &mut (*st).rows;
                staged.settle()?;
                if !is_commit && staged.parts().iter().any(|part| has_wide_of(&part.rows, sub)) {
                    sift_fsm_note_orphans(&(*st).locator);
                }
                staged.end_sub(sub, is_commit.then_some(parent))?;
                let heir = is_commit.then_some(parent);
                sift_stage_updates_end_sub(&mut (*st).updates, sub, heir);
                (*st).dels.end_sub(sub, heir)?;
                (*st).sub_max = parent;
            }
            sift_cdi_cache_staged_changed(st);
            if !is_commit {
                sift_cdi_cache_sub_aborted(st.cast());
            }
            if !(*st).host_stage.is_null() {
                let event = if is_commit { SIFT_STAGE_SUB_COMMIT } else { SIFT_STAGE_SUB_ABORT };
                sift_r3_stg_host_event_try(None, &mut *st, event, sub, parent)?;
            }
        }
        Ok(())
    }
}
unsafe extern "C" fn stages_at_xact(event: c_int, _: *mut c_void) {
    // SAFETY: PostgreSQL calls this on the backend thread.
    unsafe { pg_global::result(|| on_xact_event(event)) };
}
unsafe extern "C" fn stages_at_sub(event: c_int, sub: u32, parent: u32, _: *mut c_void) {
    if matches!(event, SUBXACT_EVENT_COMMIT_SUB | SUBXACT_EVENT_ABORT_SUB) {
        // SAFETY: as above.
        unsafe { pg_global::result(|| on_sub_end(event == SUBXACT_EVENT_COMMIT_SUB, sub, parent)) };
    }
}
pub unsafe fn sift_r3_stage_discard(rel: *mut HostRel) -> Result<(), SiftError> {
    let loc = unsafe { sift_r3_uniq_rel_locator(rel) };
    let st = stage_find(&loc);
    if !st.is_null() {
        unsafe { drop_stage(st)? };
    }
    Ok(())
}
pub unsafe fn sift_r3_stage_get(
    rel: *mut HostRel,
    spec: *const sift_abi::handles::SiftAggSpec,
    out: *mut *mut CTxnStage,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            let st = stage_of(&*rel);
            let sgen = (*spec.cast::<sift_pg_base::abi::CSiftPartSpec>()).r#gen;
            if !st.is_null() {
                let cur_gen = (*st).spec.r#gen;
                if sgen != 0 && cur_gen == sgen {
                    *out = st;
                    return Ok(());
                }
                if same_part_spec(&(*st).spec, spec.cast()) {
                    (*st).spec.r#gen = sgen;
                    *out = st;
                    return Ok(());
                }
                flush_rows_and_deletes_impl(&*rel, &mut *st, false, true)?;
                drop_stage(st)?;
            }
            STAGES_END.with(|known| call_at_end(known, Some(stages_at_xact), Some(stages_at_sub)))?;
            let nst = sift_r3_stg_alloc_new_try(&*rel, spec.cast())?;
            STAGES.with(|c| c.borrow_mut().push(nst));
            STAGE_EPOCH.fetch_add(1, Ordering::Relaxed);
            *out = nst;
            Ok(())
        })
    }
}
pub unsafe fn sift_r3_stage_host_staged(st: *mut CTxnStage, bytes: u64) -> Result<(), SiftError> {
    unsafe {
        host_mem_set(&mut *st, bytes);
        bound_stages(st)
    }
}
#[derive(Debug)]
pub struct SiftR3StageAddArgs {
    pub rel: *mut HostRel,
    pub st: *mut CTxnStage,
    pub key: *const u8,
    pub tid: u64,
    pub by: CStageBy,
    pub cells: *const u8,
    pub elem: *const *const u8,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_stage_add(
    SiftR3StageAddArgs { rel, st, key, tid, by, cells, elem, err }: SiftR3StageAddArgs,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            if by.provisional && (*st).row_source == SIFT_STAGE_HEAP_REFS {
                return sift_r3_stage_queue_update(&mut *st, tid, by);
            }
            let head = RowHead { tid, xmin: by.xid, cmin: by.cid, subxid: by.sub };
            stage_row_impl(&*rel, &mut *st, &*key.cast(), head, cells.cast(), elem.cast(), by.row_bounds)?;
            bound_stages(ptr::null())
        })
    }
}
