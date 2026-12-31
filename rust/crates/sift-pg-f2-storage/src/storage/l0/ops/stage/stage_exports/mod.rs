pub mod tail;
pub use self::tail::{
    SiftR3StageAddBatchArgs, sift_r3_stage_add_batch, sift_r3_stage_cancel_tid, sift_r3_stage_dead,
    sift_r3_stage_delete, sift_r3_stage_delete_spec_abort, sift_r3_stage_delete_update, sift_r3_stage_find_insert,
    sift_r3_stage_flush, sift_r3_stage_flush_all, sift_r3_stage_flush_host_pending, sift_r3_stage_flush_with_deletes,
    sift_r3_stage_holds_in, sift_r3_stage_rows_among, sift_r3_stage_stream_dead,
};
use super::*;
pub unsafe fn sift_stage_define_gucs() {
    unsafe { sift_r3_stg_define_gucs() };
}
pub unsafe extern "C" fn sift_stage_epoch() -> u64 {
    STAGE_EPOCH.load(Ordering::Relaxed)
}
pub unsafe extern "C" fn sift_part_spec_stamp(spec: *mut sift_abi::handles::SiftAggSpec) {
    let g = SPEC_LAST_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    unsafe { (*spec.cast::<sift_pg_base::abi::CSiftPartSpec>()).r#gen = g };
}
pub use crate::storage::l0::ops::stage::sift_r3_stg_bulk_budget as sift_stage_bulk_budget;
pub unsafe fn sift_stage_host_dropped(st: *mut CTxnStage, bytes: u64) {
    unsafe { host_mem_set(st, bytes) };
}
pub unsafe fn sift_stage_set_bulk(st: *mut CTxnStage, flush_rows: u32, budget_bytes: u64) {
    unsafe { ((*st).bulk_rows, (*st).bulk_budget) = (flush_rows, budget_bytes) };
}
pub unsafe fn sift_stage_peek(rel: *mut HostRel) -> *const CTxnStage {
    unsafe { stage_of(rel) }
}
pub unsafe extern "C" fn sift_stage_rows(rel: *mut HostRel) -> u64 {
    unsafe { stage_of(rel).as_ref().map_or(0, |st| rows_of(st).len() as u64) }
}
pub unsafe extern "C" fn sift_stage_has_pending(rel: *mut HostRel) -> bool {
    unsafe { stage_of(rel).as_ref().is_some_and(|st| stage_holds(st)) }
}
pub unsafe extern "C" fn sift_r3_stage_xact_cb(kind: c_int, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            if kind == 1 {
                sift_r3_stg_push_active_snap_try()?;
                let res = (|| -> Result<(), SiftError> {
                    for st in stages() {
                        let rel = if stage_holds(st) { sift_r3_stg_stage_rel_open_try(st)? } else { ptr::null_mut() };
                        let step = if !rel.is_null() && !sift_r3_stg_quarantine_skips(rel.cast()) {
                            flush_rows_and_deletes_impl(rel.cast(), st, true, true)
                        } else {
                            sift_r3_stage_drain_updates(ptr::null_mut(), st)
                        };
                        if !rel.is_null() {
                            sift_r3_stg_rel_close(rel.cast());
                        }
                        step?;
                    }
                    Ok(())
                })();
                sift_r3_stg_pop_active_snap();
                return res;
            }
            if kind == 2 {
                for st in stages() {
                    if rows_of(st).parts().iter().any(|part| has_wide(&part.rows)) {
                        sift_fsm_note_orphans(&(*st).locator);
                    }
                }
            }
            stages().into_iter().for_each(|st| host_mem_set(st, 0));
            STAGES.with(|c| c.borrow_mut().clear());
            sift_r3_stg_update_pool_reset();
            STAGE_EPOCH.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_r3_stage_subxact_cb(
    is_commit: bool,
    my_subid: u32,
    parent_subid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            for st in stages() {
                if (*st).sub_max >= my_subid {
                    sift_r3_stg_note_sub_scan();
                    let staged = rows_of(st);
                    staged.settle()?;
                    if !is_commit && staged.parts().iter().any(|part| has_wide_of(&part.rows, my_subid)) {
                        sift_fsm_note_orphans(&(*st).locator);
                    }
                    staged.end_sub(my_subid, is_commit.then_some(parent_subid))?;
                    let parent = if is_commit { parent_subid } else { 0 };
                    sift_stage_updates_end_sub(st, my_subid, parent);
                    sift_r3_stage_del_end_sub(st, my_subid, parent)?;
                    (*st).sub_max = parent_subid;
                }
                sift_cdi_cache_staged_changed(st);
                if !is_commit {
                    sift_cdi_cache_sub_aborted(st.cast());
                }
                if !(*st).host_stage.is_null() {
                    let event = if is_commit { SIFT_STAGE_SUB_COMMIT } else { SIFT_STAGE_SUB_ABORT };
                    sift_r3_stg_host_event_try(ptr::null_mut(), st, event, my_subid, parent_subid)?;
                }
            }
            Ok(())
        })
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
            let st = stage_of(rel);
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
                flush_rows_and_deletes_impl(rel, st, false, true)?;
                drop_stage(st)?;
            }
            let nst = sift_r3_stg_alloc_new_try(rel, spec.cast())?;
            STAGES.with(|c| c.borrow_mut().push(nst));
            STAGE_EPOCH.fetch_add(1, Ordering::Relaxed);
            *out = nst;
            Ok(())
        })
    }
}
pub unsafe fn sift_r3_stage_host_staged(st: *mut CTxnStage, bytes: u64) -> Result<(), SiftError> {
    unsafe {
        host_mem_set(st, bytes);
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
                let wm = sift_r3_stg_work_mem_bytes();
                sift_r3_stg_update_pool_set_budget((wm / 4) as usize);
                sift_r3_stage_queue_update(st, sift_r3_stg_update_pool_ptr(), tid, by)?;
                return Ok(());
            }
            let head = RowHead { tid, xmin: by.xid, cmin: by.cid, subxid: by.sub };
            stage_row_impl(rel, st, &*key.cast(), head, cells.cast(), elem.cast(), by.row_bounds)
        })
    }
}
