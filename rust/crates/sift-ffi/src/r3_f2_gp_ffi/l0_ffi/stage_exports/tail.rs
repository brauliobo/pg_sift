//! Split submodule of `stage_exports`.

use super::*;

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_stage_add_batch(
    rel: *mut c_void,
    st: *mut c_void,
    n: c_int,
    keys: *const [u8; SIFT_BOUND_BYTES],
    tids: *const u64,
    by: CStageBy,
    cells: *const u8,
    elem: *const *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let nc = spec_ncols(st_spec(st)) as usize;
        let mut eb = SiftErrBuf::zeroed();
        for i in 0..n as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let key = unsafe { keys.add(i).cast::<u8>() };
            let mut p = ptr::null_mut();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_stage_part_get(rel, st, key, &mut p, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let c_ptr = unsafe { cells.add(i * nc * SIZEOF_SIFT_CELL) };
            let e_ptr = if !elem.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { elem.add(i * nc) }
            } else {
                ptr::null()
            };
            stage_row_impl(
                rel,
                st,
                p,
                key,
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *tids.add(i) },
                by.xid,
                by.cid,
                by.sub,
                c_ptr,
                e_ptr,
                ptr::null(),
            )?;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_delete(
    st: *mut c_void,
    key: *const u8,
    tid: u64,
    by: CStageBy,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, { add_delete_impl(st, key, tid, 0, by, false) })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_delete_update(
    st: *mut c_void,
    key: *const u8,
    old_tid: u64,
    new_tid: u64,
    by: CStageBy,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        add_delete_impl(st, key, old_tid, new_tid, by, true)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_delete_spec_abort(
    st: *mut c_void,
    key: *const u8,
    tid: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let by = CStageBy {
            xid: FROZEN_XID,
            cid: u32::MAX,
            sub: 0,
            ..CStageBy::default()
        };
        add_delete_impl(st, key, tid, 0, by, false)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_cancel_tid(
    st: *mut c_void,
    tid: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { *st_total_rows_mut(st) } == 0
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            || tid < unsafe { *st_tid_min_mut(st) }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            || tid > unsafe { *st_tid_max_mut(st) }
        {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = false };
            return Ok(());
        }
        tid_htab_ensure(st)?;
        let Some((first, mut row_idx)) = tid_last_row(st, tid) else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = false };
            return Ok(());
        };
        let mut eb = SiftErrBuf::zeroed();
        loop {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let p = unsafe { (*st_parts_slot(st)).add(first as usize) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rb = unsafe { (*p).rb };
            let last = (rb_n(rb) - 1) as u32;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let moved = unsafe { *rb_tid(rb).add(last as usize) };
            let slot = tid_htab_find(
                st,
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *rb_tid(rb).add(row_idx as usize) },
                first,
                row_idx,
            );
            if !slot.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { (*slot).part_idx = SIFT_STG_TID_TOMB };
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *st_tid_htab_live_mut(st) -= 1 };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let move_last = unsafe { sift_r3_stg_rowbuf_drops_move_last(rb) };
            let sx = rb_subxid(rb);
            if !move_last
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                || (unsafe { !(*p).sub_disordered }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    && unsafe { *sx.add(row_idx as usize) != *sx.add(last as usize) })
            {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let rc = unsafe { sift_r3_stage_part_mark_dropped(st, p, row_idx, &mut eb) };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
            } else {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let rc = unsafe { sift_r3_l0_rowbuf_drop_at_try(rb, row_idx as c_int, &mut eb) };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                if row_idx != last {
                    let mslot = tid_htab_find(st, moved, first, last);
                    if !mslot.is_null() {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { (*mslot).row_idx = row_idx };
                    }
                }
            }
            if move_last {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let rc = unsafe { sift_r3_stage_part_trim_tail(st, p, &mut eb) };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_stage_part_changed(st, p) };
            match tid_last_row(st, tid) {
                Some((pidx, ridx)) if pidx == first => row_idx = ridx,
                _ => break,
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = true };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_find_insert(
    rel: *mut c_void,
    tid: u64,
    xmin: *mut u32,
    cmin: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let st = stage_of(rel);
        if st.is_null()
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            || unsafe { *st_total_rows_mut(st) } == 0
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            || tid < unsafe { *st_tid_min_mut(st) }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            || tid > unsafe { *st_tid_max_mut(st) }
        {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = false };
            return Ok(());
        }
        tid_htab_ensure(st)?;
        let Some((pidx, ridx)) = tid_last_row(st, tid) else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = false };
            return Ok(());
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rb = unsafe { (*(*st_parts_slot(st)).add(pidx as usize)).rb };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *xmin = *rb_xmin(rb).add(ridx as usize);
            *cmin = *rb_cmin(rb).add(ridx as usize);
            *out = true;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_holds_in(
    rel: *mut c_void,
    lo: u64,
    hi: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let st = stage_of(rel);
        if st.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if !unsafe { *st_updates_slot(st) }.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = true };
            return Ok(());
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if st_host_pending(st) > 0 && unsafe { sift_r3_stg_host_holds_in(st, lo, hi) } {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = true };
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { *st_total_rows_mut(st) } == 0
            || lo > hi
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            || hi < unsafe { *st_tid_min_mut(st) }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            || lo > unsafe { *st_tid_max_mut(st) }
        {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = false };
            return Ok(());
        }
        if hi - lo > SIFT_STG_POINT_PROBES {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let np = unsafe { *st_nparts_mut(st) } as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let parts = unsafe { *st_parts_slot(st) };
            for i in 0..np {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                if part_holds_in(unsafe { &*parts.add(i) }, lo, hi) {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *out = true };
                    return Ok(());
                }
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = false };
            return Ok(());
        }
        tid_htab_ensure(st)?;
        let mut tid = lo;
        loop {
            if tid_htab_has(st, tid) {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *out = true };
                return Ok(());
            }
            if tid == hi {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *out = false };
                return Ok(());
            }
            tid += 1;
        }
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_rows_among(
    rel: *mut c_void,
    tids: *const u64,
    n: c_int,
    held: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let st = stage_of(rel);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if st.is_null() || n == 0 || unsafe { *st_total_rows_mut(st) } == 0 {
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let np = unsafe { *st_nparts_mut(st) } as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let parts = unsafe { *st_parts_slot(st) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let tmin = unsafe { *st_tid_min_mut(st) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let tmax = unsafe { *st_tid_max_mut(st) };
        for i in 0..n as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let t = unsafe { *tids.add(i) };
            if (t & 0xFFFF) == 0xFFFF {
                let lo = t & !0xFFFFu64;
                if tmin <= t && tmax >= lo {
                    for j in 0..np {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        if part_holds_in(unsafe { &*parts.add(j) }, lo, t) {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe { *held.add(i) = true };
                            break;
                        }
                    }
                }
            } else {
                tid_htab_ensure(st)?;
                if tid_htab_has(st, t) {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *held.add(i) = true };
                }
            }
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_stream_dead(
    rel: *mut c_void,
    snap: *mut c_void,
    emit: unsafe extern "C" fn(*mut c_void, *mut u64, c_int),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_stage_del_stream(stage_of(rel), snap, emit, arg, err) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_dead(
    rel: *mut c_void,
    snap: *mut c_void,
    n_out: *mut c_int,
    out: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *n_out = 0;
            *out = ptr::null_mut();
        }
        let st = stage_of(rel);
        if st.is_null() {
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ndels = unsafe { *st_ndels_mut(st) } as usize;
        if ndels == 0 {
            return Ok(());
        }
        let dead = scope_alloc(ndels * 8, false)?.cast::<u64>();
        let dels = st_dels(st);
        let mut n = 0usize;
        for i in 0..ndels {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let d = unsafe { &*dels.add(i) };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            if unsafe { sift_vis_deleted(d.xmax, d.cmax, snap) } {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *dead.add(n) = d.tid };
                n += 1;
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            core::slice::from_raw_parts_mut(dead, n).sort_unstable();
            *n_out = n as c_int;
            *out = dead;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_flush(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(err, {
        let st = stage_of(rel);
        if !st.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_stage_drain_updates(rel, st, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            flush_stage_rows_impl(rel, st, false)?;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_flush_host_pending(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let st = stage_of(rel);
        if !st.is_null() && st_host_pending(st) > 0 {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_stage_flush(rel, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_flush_with_deletes(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let st = stage_of(rel);
        if !st.is_null() {
            flush_rows_and_deletes_impl(rel, st, false, true)?;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_flush_all(err: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(err, {
        let list: Vec<*mut c_void> = STAGES.with(|c| c.borrow().clone());
        let mut eb = SiftErrBuf::zeroed();
        for st in list {
            let mut rel = ptr::null_mut();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_stg_stage_rel_open_try(st, &mut rel, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            if rel.is_null() {
                continue;
            }
            let res = flush_rows_and_deletes_impl(rel, st, false, true);
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_stg_rel_close(rel) };
            res?;
        }
        Ok(())
    })
}
