//! C-ABI exports for `stage.rs`.

pub mod tail;
pub use self::tail::{
    sift_r3_stage_add_batch, sift_r3_stage_cancel_tid, sift_r3_stage_dead, sift_r3_stage_delete,
    sift_r3_stage_delete_spec_abort, sift_r3_stage_delete_update, sift_r3_stage_find_insert,
    sift_r3_stage_flush, sift_r3_stage_flush_all, sift_r3_stage_flush_host_pending,
    sift_r3_stage_flush_with_deletes, sift_r3_stage_holds_in, sift_r3_stage_rows_among,
    sift_r3_stage_stream_dead,
};

use super::*;

// ---- Direct non-throwing C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_stage_define_gucs() {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_stg_define_gucs() };
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_epoch() -> u64 {
    STAGE_EPOCH.load(Ordering::Relaxed)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_spec_stamp(spec: *mut c_void) {
    let g = SPEC_LAST_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *spec.byte_add(168).cast::<u64>() = g };
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_stage_part_changed(st: *mut sift_abi::HostTransactionStage, p: *mut CStagePart) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rb = unsafe { (*p).rb };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let live = (rb_n(rb) - unsafe { (*p).ndropped }) as u32;
    let mb = rb_mem_bytes(rb) as u64;
    let (old_mb, old_r) = unsafe { (*part_mem_seen_mut(p), *part_rows_seen_mut(p)) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *st_mem_bytes_mut(st) = (*st_mem_bytes_mut(st))
            .wrapping_add(mb)
            .wrapping_sub(old_mb);
        *st_total_rows_mut(st) = (*st_total_rows_mut(st))
            .wrapping_add(live as u64)
            .wrapping_sub(old_r as u64);
        *part_mem_seen_mut(p) = mb;
        *part_rows_seen_mut(p) = live;
    }
    STAGES_MEM.with(|m| {
        let mut v = m.borrow_mut();
        *v = v.wrapping_add(mb).wrapping_sub(old_mb);
    });
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_stage_reset_parts(st: *mut sift_abi::HostTransactionStage) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let nparts = unsafe { *st_nparts_mut(st) } as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let parts = unsafe { *st_parts_slot(st) };
    for i in 0..nparts {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_r3_l0_rowbuf_free((*parts.add(i)).rb);
            sift_r3_l0_bms_free((*parts.add(i)).dropped);
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mb = unsafe { *st_mem_bytes_mut(st) };
    sift_r3_l0_mem_release_os(mb as usize);
    STAGES_MEM.with(|m| {
        let mut v = m.borrow_mut();
        *v = v.wrapping_sub(mb);
    });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *st_nparts_mut(st) = 0;
        *st_mem_bytes_mut(st) = 0;
        *st_total_rows_mut(st) = 0;
        *st_ndropped_mut(st) = 0;
        *st_tid_min_mut(st) = u64::MAX;
        *st_tid_max_mut(st) = 0;
        let ht = *st_part_htab_slot(st);
        if !ht.is_null() {
            let cap = (*st_part_htab_mask_mut(st) as usize) + 1;
            ptr::write_bytes(ht.cast::<u8>(), 0, cap * 4);
        }
        sift_stage_tid_invalidate(st);
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_stage_tid_invalidate(st: *mut sift_abi::HostTransactionStage) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *st_tid_htab_valid_mut(st) = false };
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_stage_bulk_budget() -> u64 {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_stg_bulk_budget() }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_stage_host_dropped(
    st: *mut sift_abi::HostTransactionStage,
    bytes: u64,
) {
    host_mem_set(st, bytes);
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_stage_set_bulk(
    st: *mut sift_abi::HostTransactionStage,
    flush_rows: u32,
    budget_bytes: u64,
) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *st_bulk_rows_mut(st) = flush_rows;
        *st_bulk_budget_mut(st) = budget_bytes;
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_stage_peek(
    rel: *mut sift_abi::HostRel,
) -> *const sift_abi::HostTransactionStage {
    stage_of(rel).cast_const()
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_rows(rel: *mut sift_abi::HostRel) -> u64 {
    let st = stage_of(rel);
    if st.is_null() {
        0
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *st_total_rows_mut(st) }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_has_pending(rel: *mut sift_abi::HostRel) -> bool {
    let st = stage_of(rel);
    !st.is_null() && stage_holds(st)
}

// ---- Throwing C entrypoints & xact/subxact callbacks ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_stage_xact_cb(kind: c_int, err: *mut SiftErrBuf) -> SiftStatus {
    {
        let _f = || {
            let mut eb = SiftErrBuf::zeroed();
            if kind == 1 {
                // PRE_COMMIT / PRE_PREPARE
                let list: Vec<*mut sift_abi::HostTransactionStage> =
                    STAGES.with(|c| c.borrow().clone());
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let rc = unsafe { sift_r3_stg_push_active_snap_try(&mut eb) };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                let res = (|| -> Result<(), SiftError> {
                    for st in list {
                        let mut rel = ptr::null_mut();
                        if stage_holds(st) {
                            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                            let rc =
                                unsafe { sift_r3_stg_stage_rel_open_try(st, &mut rel, &mut eb) };
                            if rc != SiftStatus::Ok {
                                return Err(err_from_buf(rc, &eb));
                            }
                        }
                        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                        let step = if !rel.is_null()
                            && !unsafe { sift_r3_stg_quarantine_skips(rel.cast()) }
                        {
                            flush_rows_and_deletes_impl(rel.cast(), st, true, true)
                        } else {
                            let rc =
                            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                            unsafe { sift_pg_base::guard::run_ffi(&mut eb, || sift_r3_stage_drain_updates(ptr::null_mut(), st)) };
                            if rc != SiftStatus::Ok {
                                Err(err_from_buf(rc, &eb))
                            } else {
                                Ok(())
                            }
                        };
                        if !rel.is_null() {
                            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                            unsafe { sift_r3_stg_rel_close(rel.cast()) };
                        }
                        step?;
                    }
                    Ok(())
                })();
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_stg_pop_active_snap() };
                return res;
            }
            // COMMIT / PREPARE / ABORT (kind == 2 for abort, 3 for commit/prepare)
            if kind == 2 {
                STAGES.with(|c| {
                    for &st in c.borrow().iter() {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let np = unsafe { *st_nparts_mut(st) } as usize;
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let parts = unsafe { *st_parts_slot(st) };
                        for i in 0..np {
                            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                            if unsafe { sift_r3_stg_rowbuf_has_wide((*parts.add(i)).rb, 0) } {
                                let loc = st_locator(st);
                                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                                unsafe { sift_r3_stg_fsm_note_orphans_loc(&loc) };
                                break;
                            }
                        }
                    }
                });
            }
            STAGES.with(|c| c.borrow_mut().clear());
            STAGES_MEM.with(|m| *m.borrow_mut() = 0);
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_stg_update_pool_reset() };
            STAGE_EPOCH.fetch_add(1, Ordering::Relaxed);
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_stage_subxact_cb(
    is_commit: bool,
    my_subid: u32,
    parent_subid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let list: Vec<*mut sift_abi::HostTransactionStage> =
                STAGES.with(|c| c.borrow().clone());
            let parent = if is_commit { parent_subid } else { 0 };
            let mut eb = SiftErrBuf::zeroed();
            for st in list {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                if unsafe { *st_sub_max_mut(st) } >= my_subid {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_stg_note_sub_scan() };
                    stage_compact(st)?;
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let np = unsafe { *st_nparts_mut(st) } as usize;
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let parts = unsafe { *st_parts_slot(st) };
                    for i in 0..np {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let p = unsafe { parts.add(i) };
                        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                        if !is_commit && unsafe { sift_r3_stg_rowbuf_has_wide((*p).rb, my_subid) } {
                            let loc = st_locator(st);
                            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                            unsafe { sift_r3_stg_fsm_note_orphans_loc(&loc) };
                        }
                        let mut dropped = 0;
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let rc = unsafe {
                            sift_r3_stg_rowbuf_drop_sub_try(
                                (*p).rb,
                                my_subid,
                                parent,
                                !(*p).sub_disordered,
                                &mut dropped,
                                &mut eb,
                            )
                        };
                        if rc != SiftStatus::Ok {
                            return Err(err_from_buf(rc, &eb));
                        }
                        if dropped > 0 {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe {
                                sift_stage_part_changed(st, p);
                                sift_stage_tid_invalidate(st);
                            }
                        }
                    }
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_stage_updates_end_sub(st, my_subid, parent) };
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_stage_del_end_sub(st, my_subid, parent) }?;
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *st_sub_max_mut(st) = parent_subid };
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_stg_cdi_changed(st);
                    if !is_commit {
                        sift_r3_stg_cdi_sub_aborted(st.cast());
                    }
                }
                if !st_host_stage(st).is_null() {
                    let ev = if is_commit {
                        SIFT_STAGE_SUB_COMMIT
                    } else {
                        SIFT_STAGE_SUB_ABORT
                    };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let rc = unsafe {
                        sift_r3_stg_host_event_try(
                            ptr::null_mut(),
                            st,
                            ev,
                            my_subid,
                            parent_subid,
                            &mut eb,
                        )
                    };
                    if rc != SiftStatus::Ok {
                        return Err(err_from_buf(rc, &eb));
                    }
                }
            }
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stage_discard(
    rel: *mut sift_abi::HostRel,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let loc = unsafe { sift_r3_uniq_rel_locator(rel) };
    let st = stage_find(&loc);
    if !st.is_null() {
        drop_stage(st)?;
    }
    Ok(())
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_get(
    rel: *mut sift_abi::HostRel,
    spec: *const c_void,
    out: *mut *mut sift_abi::HostTransactionStage,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            let st = stage_of(rel);
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let sgen = unsafe { *spec.byte_add(168).cast::<u64>() };
            if !st.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let cur_gen = unsafe { *st_spec(st).byte_add(168).cast::<u64>() };
                if sgen != 0 && cur_gen == sgen {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *out = st };
                    return Ok(());
                }
                // SAFETY: compares `SiftPartSpec` structs in Rust.
                if unsafe { same_part_spec(st_spec(st), spec) } {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        *st_spec(st).cast_mut().byte_add(168).cast::<u64>() = sgen;
                        *out = st;
                    }
                    return Ok(());
                }
                flush_rows_and_deletes_impl(rel, st, false, true)?;
                drop_stage(st)?;
            }
            let mut nst = ptr::null_mut();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_stg_alloc_new_try(rel, spec, &mut nst) }?;
            STAGES.with(|c| c.borrow_mut().push(nst));
            STAGE_EPOCH.fetch_add(1, Ordering::Relaxed);
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = nst };
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stage_row_added(
    st: *mut sift_abi::HostTransactionStage,
    p: *mut CStagePart,
    tid: u64,
) -> Result<(), sift_host::SiftError> {
    stage_row_added_impl(st, p, tid)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stage_host_staged(
    st: *mut sift_abi::HostTransactionStage,
    bytes: u64,
) -> Result<(), SiftError> {
    host_mem_set(st, bytes);
    bound_stages(st)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_stage_add(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTransactionStage,
    key: *const u8,
    tid: u64,
    by: CStageBy,
    cells: *const u8,
    elem: *const *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            if by.provisional && st_row_source(st) == SIFT_STAGE_HEAP_REFS {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let wm = unsafe { sift_r3_stg_work_mem_bytes() };
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_stg_update_pool_set_budget((wm / 4) as usize) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { sift_r3_stage_queue_update(st, sift_r3_stg_update_pool_ptr(), tid, by) }?;
                return Ok(());
            }
            let mut p = ptr::null_mut();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_stage_part_get(rel, st, key, &mut p) }?;
            stage_row_impl(
                rel,
                st,
                p,
                key,
                tid,
                by.xid,
                by.cid,
                by.sub,
                cells,
                elem,
                by.row_bounds,
            )
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}
