//! Split submodule of `stage_exports`.

use super::*;

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_stage_add_batch(
    rel: *mut sift_abi::HostRel,
    st: *mut sift_abi::HostTransactionStage,
    n: c_int,
    keys: *const [u8; SIFT_BOUND_BYTES],
    tids: *const u64,
    by: CStageBy,
    cells: *const u8,
    elem: *const *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || {
                let nc = spec_ncols(st_spec(st)) as usize;
                for i in 0..n as usize {
                    let key = keys.add(i).cast::<u8>();
                    let mut p = ptr::null_mut();
                    sift_r3_stage_part_get(rel, st, key, &mut p)?;
                    let c_ptr = cells.add(i * nc * SIZEOF_SIFT_CELL);
                    let e_ptr = if !elem.is_null() {
                        elem.add(i * nc)
                    } else {
                        ptr::null()
                    };
                    stage_row_impl(
                        rel,
                        st,
                        p,
                        key,
                        *tids.add(i),
                        by.xid,
                        by.cid,
                        by.sub,
                        c_ptr,
                        e_ptr,
                        ptr::null(),
                    )?;
                }
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_delete(
    st: *mut sift_abi::HostTransactionStage,
    key: *const u8,
    tid: u64,
    by: CStageBy,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || add_delete_impl(st, key, tid, 0, by, false);
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_delete_update(
    st: *mut sift_abi::HostTransactionStage,
    key: *const u8,
    old_tid: u64,
    new_tid: u64,
    by: CStageBy,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || add_delete_impl(st, key, old_tid, new_tid, by, true);
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stage_delete_spec_abort(
    st: *mut sift_abi::HostTransactionStage,
    key: *const u8,
    tid: u64,
) -> Result<(), sift_host::SiftError> {
    let by = CStageBy {
        xid: FROZEN_XID,
        cid: u32::MAX,
        sub: 0,
        ..CStageBy::default()
    };
    add_delete_impl(st, key, tid, 0, by, false)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stage_cancel_tid(
    st: *mut sift_abi::HostTransactionStage,
    tid: u64,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if *st_total_rows_mut(st) == 0 || tid < *st_tid_min_mut(st) || tid > *st_tid_max_mut(st) {
            *out = false;
            return Ok(());
        }
        tid_htab_ensure(st)?;
        let Some((first, mut row_idx)) = tid_last_row(st, tid) else {
            *out = false;
            return Ok(());
        };
        let mut eb = SiftErrBuf::zeroed();
        loop {
            let p = (*st_parts_slot(st)).add(first as usize);
            let rb = (*p).rb;
            let last = (rb_n(rb) - 1) as u32;
            let moved = *rb_tid(rb).add(last as usize);
            let slot = tid_htab_find(st, *rb_tid(rb).add(row_idx as usize), first, row_idx);
            if !slot.is_null() {
                (*slot).part_idx = SIFT_STG_TID_TOMB;
            }
            *st_tid_htab_live_mut(st) -= 1;
            let move_last = sift_r3_stg_rowbuf_drops_move_last(rb);
            let sx = rb_subxid(rb);
            if !move_last
                || (!(*p).sub_disordered && *sx.add(row_idx as usize) != *sx.add(last as usize))
            {
                sift_r3_stage_part_mark_dropped(st, p, row_idx)?;
            } else {
                let rc = sift_r3_l0_rowbuf_drop_at_try(rb, row_idx as c_int, &mut eb);
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                if row_idx != last {
                    let mslot = tid_htab_find(st, moved, first, last);
                    if !mslot.is_null() {
                        (*mslot).row_idx = row_idx;
                    }
                }
            }
            if move_last {
                sift_r3_stage_part_trim_tail(st, p)?;
            }
            sift_stage_part_changed(st, p);
            match tid_last_row(st, tid) {
                Some((pidx, ridx)) if pidx == first => row_idx = ridx,
                _ => break,
            }
        }
        *out = true;
        Ok(())
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stage_find_insert(
    rel: *mut sift_abi::HostRel,
    tid: u64,
    xmin: *mut u32,
    cmin: *mut u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let st = stage_of(rel);
        if st.is_null()
            || *st_total_rows_mut(st) == 0
            || tid < *st_tid_min_mut(st)
            || tid > *st_tid_max_mut(st)
        {
            *out = false;
            return Ok(());
        }
        tid_htab_ensure(st)?;
        let Some((pidx, ridx)) = tid_last_row(st, tid) else {
            *out = false;
            return Ok(());
        };
        let rb = (*(*st_parts_slot(st)).add(pidx as usize)).rb;

        *xmin = *rb_xmin(rb).add(ridx as usize);
        *cmin = *rb_cmin(rb).add(ridx as usize);
        *out = true;

        Ok(())
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stage_holds_in(
    rel: *mut sift_abi::HostRel,
    lo: u64,
    hi: u64,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let st = stage_of(rel);
        if st.is_null() {
            *out = false;
            return Ok(());
        }
        if !(*st_updates_slot(st)).is_null() {
            *out = true;
            return Ok(());
        }
        if st_host_pending(st) > 0 && sift_r3_stg_host_holds_in(st, lo, hi) {
            *out = true;
            return Ok(());
        }
        if *st_total_rows_mut(st) == 0
            || lo > hi
            || hi < *st_tid_min_mut(st)
            || lo > *st_tid_max_mut(st)
        {
            *out = false;
            return Ok(());
        }
        if hi - lo > SIFT_STG_POINT_PROBES {
            let np = (*st_nparts_mut(st)) as usize;
            let parts = *st_parts_slot(st);
            for i in 0..np {
                if part_holds_in(&*parts.add(i), lo, hi) {
                    *out = true;
                    return Ok(());
                }
            }
            *out = false;
            return Ok(());
        }
        tid_htab_ensure(st)?;
        let mut tid = lo;
        loop {
            if tid_htab_has(st, tid) {
                *out = true;
                return Ok(());
            }
            if tid == hi {
                *out = false;
                return Ok(());
            }
            tid += 1;
        }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stage_rows_among(
    rel: *mut sift_abi::HostRel,
    tids: *const u64,
    n: c_int,
    held: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let st = stage_of(rel);
        if st.is_null() || n == 0 || *st_total_rows_mut(st) == 0 {
            return Ok(());
        }
        let np = (*st_nparts_mut(st)) as usize;
        let (parts, tmin, tmax) = (*st_parts_slot(st), *st_tid_min_mut(st), *st_tid_max_mut(st));
        for (i, &t) in sift_pg_base::guard::opt_slice(tids, n as usize)
            .iter()
            .enumerate()
        {
            if (t & 0xFFFF) == 0xFFFF {
                let lo = t & !0xFFFFu64;
                if tmin <= t && tmax >= lo {
                    for j in 0..np {
                        if part_holds_in(&*parts.add(j), lo, t) {
                            *held.add(i) = true;
                            break;
                        }
                    }
                }
            } else {
                tid_htab_ensure(st)?;
                if tid_htab_has(st, t) {
                    *held.add(i) = true;
                }
            }
        }
        Ok(())
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stage_stream_dead(
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    emit: impl FnMut(&mut [u64]) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_stage_del_stream(stage_of(rel), snap, emit) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stage_dead(
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    n_out: *mut c_int,
    out: *mut *mut u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *n_out = 0;
        *out = ptr::null_mut();

        let st = stage_of(rel);
        if st.is_null() {
            return Ok(());
        }
        let ndels = (*st_ndels_mut(st)) as usize;
        if ndels == 0 {
            return Ok(());
        }
        let dead = scope_alloc(ndels * 8, false)?.cast::<u64>();
        let dels = st_dels(st);
        let mut n = 0usize;
        for d in sift_pg_base::guard::opt_slice(dels, ndels) {
            if sift_vis_deleted(d.xmax, d.cmax, snap) {
                *dead.add(n) = d.tid;
                n += 1;
            }
        }

        core::slice::from_raw_parts_mut(dead, n).sort_unstable();
        *n_out = n as c_int;
        *out = dead;

        Ok(())
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stage_flush(rel: *mut sift_abi::HostRel) -> Result<(), sift_host::SiftError> {
    let st = stage_of(rel);
    if !st.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_stage_drain_updates(rel, st) }?;
        flush_stage_rows_impl(rel, st, false)?;
    }
    Ok(())
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stage_flush_host_pending(
    rel: *mut sift_abi::HostRel,
) -> Result<(), sift_host::SiftError> {
    let st = stage_of(rel);
    if !st.is_null() && st_host_pending(st) > 0 {
        unsafe { sift_r3_stage_flush(rel) }?;
    }
    Ok(())
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stage_flush_with_deletes(
    rel: *mut sift_abi::HostRel,
) -> Result<(), sift_host::SiftError> {
    let st = stage_of(rel);
    if !st.is_null() {
        flush_rows_and_deletes_impl(rel, st, false, true)?;
    }
    Ok(())
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stage_flush_all() -> Result<(), sift_host::SiftError> {
    let list: Vec<*mut sift_abi::HostTransactionStage> = STAGES.with(|c| c.borrow().clone());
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
        let res = flush_rows_and_deletes_impl(rel.cast(), st, false, true);
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_stg_rel_close(rel.cast()) };
        res?;
    }
    Ok(())
}
