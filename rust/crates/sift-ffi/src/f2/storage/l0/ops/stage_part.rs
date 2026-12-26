//! Live C-ABI cutover replacing `src/col/f2/l0/stage_part.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::l0_stage_algo::{stage_part_htab_cap, stage_part_htab_fill, stage_part_htab_find};
use sift_host::SiftError;

use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch;
use crate::f2::storage::common::{
    err_from_buf, raw_slice, raw_slice_mut, scope_free, status_from_eb,
};
use crate::f2::storage::l0::ops::{
    CL0Bounds, CStageBy, CStagePart, SIFT_BOUND_BYTES, SIFT_BOUND_TID_MAX, SIFT_STAGE_HEAP_REFS,
    rb_mem_bytes, rb_n, rb_tid, sift_r3_l0_bms_add_member_try, sift_r3_l0_bms_del_member,
    sift_r3_l0_bms_free, sift_r3_l0_bms_is_member, sift_r3_l0_cdi_restore_updates_try,
    sift_r3_l0_manifest_route_try, sift_r3_l0_mem_release_os, sift_r3_l0_phase_visit,
    sift_r3_l0_rowbuf_drop_at_try, sift_r3_l0_rowbuf_drop_if_try, sift_r3_l0_rowbuf_free,
    sift_r3_l0_rowbuf_new_try, sift_r3_l0_spool_close, sift_r3_l0_spool_pool_try,
    sift_r3_l0_spool_read_try, sift_r3_l0_spool_rewind_try, sift_r3_l0_spool_write_top_try,
    sift_r3_l0_stage_row_source_try, sift_stage_part_changed, sift_stage_tid_invalidate,
    st_cap_parts_mut, st_cx, st_dels, st_ndels_mut, st_ndropped_mut, st_nparts_mut,
    st_part_htab_mask_mut, st_part_htab_slot, st_parts_slot, st_routing_mut, st_row_source,
    st_spec, st_sub_max_mut, st_updates_slot,
};
use crate::f2::storage::l0::rowbuf::sift_r3_rb_alloc;

const UPDATE_UNCHANGED: u64 = SIFT_BOUND_TID_MAX + 1;

#[repr(C)]
struct UpdateQueue {
    next: *mut UpdateQueue,
    by: CStageBy,
    rows: *mut c_void,
    first: u64,
    n: u64,
    pos: u64,
}

#[inline]
fn part_home(mask: u32, part_id: u64) -> usize {
    (sift_f2_l0::wire::fmix64(part_id) as u32 & mask) as usize
}

fn new_rowbuf(st: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut rb = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rc = unsafe {
        sift_r3_l0_rowbuf_new_try(
            st_spec(st),
            st_row_source(st) == SIFT_STAGE_HEAP_REFS,
            &mut rb,
            &mut eb,
        )
    };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    Ok(rb)
}

fn part_htab_rebuild(st: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: reads `nparts`, frees existing `part_htab`, allocates and populates new table.
    unsafe {
        let nparts = (*st_nparts_mut(st)).max(0) as usize;
        let slot = st_part_htab_slot(st);
        if !(*slot).is_null() {
            scope_free((*slot).cast());
            *slot = ptr::null_mut();
        }
        let cap = stage_part_htab_cap(nparts);
        let mask = cap - 1;
        let mut eb = SiftErrBuf::zeroed();
        let ht =
            sift_r3_rb_alloc(st_cx(st), (cap as usize) * 4, true, false, &mut eb).cast::<u32>();
        if ht.is_null() {
            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
        }
        *slot = ht;
        *st_part_htab_mask_mut(st) = mask;
        let ht_s = raw_slice_mut(ht, cap as usize);
        let parts = raw_slice(*st_parts_slot(st), nparts);
        stage_part_htab_fill(ht_s, parts.len(), |i| parts[i].part_id);
    }
    Ok(())
}

fn stage_part_find(
    st: *const c_void,
    part_id: u64,
    key_lo: &[u8; 40],
    key_hi: &[u8; 40],
) -> *mut CStagePart {
    // SAFETY: probes `part_htab` over valid `parts` slice.
    unsafe {
        let ht = *st_part_htab_slot(st.cast_mut());
        if ht.is_null() {
            return ptr::null_mut();
        }
        let cap = (*st_part_htab_mask_mut(st.cast_mut()) as usize) + 1;
        let nparts = (*st_nparts_mut(st.cast_mut())).max(0) as usize;
        let parts_ptr = *st_parts_slot(st.cast_mut());
        let ht_s = raw_slice(ht, cap);
        let parts = raw_slice(parts_ptr, nparts);
        match stage_part_htab_find(ht_s, part_id, key_lo, key_hi, |i| {
            (parts[i].part_id, &parts[i].key_lo, &parts[i].key_hi)
        }) {
            Some(idx) => parts_ptr.add(idx),
            None => ptr::null_mut(),
        }
    }
}

unsafe extern "C" fn prefix_row_cb(_rb: *mut c_void, r: c_int, arg: *mut c_void) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    r < unsafe { *arg.cast::<c_int>() }
}

struct CancelCtx {
    dead: Vec<u64>,
    hit: Vec<bool>,
}

unsafe extern "C" fn cancel_row_cb(rb: *mut c_void, r: c_int, arg: *mut c_void) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let ctx = unsafe { &mut *arg.cast::<CancelCtx>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let tid = unsafe { *rb_tid(rb).add(r as usize) };
    if let Ok(idx) = ctx.dead.binary_search(&tid) {
        ctx.hit[idx] = true;
        true
    } else {
        false
    }
}

fn drop_updates(head: *mut *mut UpdateQueue) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let q = unsafe { *head };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *head = (*q).next };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rows = unsafe { (*q).rows };
    if !rows.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_l0_spool_close(rows) };
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { scope_free(q.cast()) };
}

fn take_update(
    head: *mut *mut UpdateQueue,
    tid: &mut u64,
    by: &mut CStageBy,
) -> Result<bool, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_l0_phase_visit(4) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let q = unsafe { *head };
    if q.is_null() {
        return Ok(false);
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let first_tid = unsafe { (*q).first } & SIFT_BOUND_TID_MAX;
    if *tid != 0 && *tid != first_tid {
        return Ok(false);
    }
    *tid = first_tid;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    *by = unsafe { (*q).by };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    by.unchanged = (unsafe { (*q).first } & UPDATE_UNCHANGED) != 0;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { (*q).pos += 1 };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { (*q).pos == (*q).n } {
        drop_updates(head);
    } else {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { (*q).pos } == 1 {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_l0_spool_rewind_try((*q).rows, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_l0_spool_read_try((*q).rows, (&raw mut (*q).first).cast(), 8, &mut eb)
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
    }
    Ok(true)
}

// ---- Exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_row_source(
    rel: *mut c_void,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0_stage_row_source_try(rel, out, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_part_get(
    rel: *mut c_void,
    st: *mut c_void,
    key: *const u8,
    out: *mut *mut CStagePart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut part_id = 0u64;
        let mut key_lo = [0u8; SIFT_BOUND_BYTES];
        let mut key_hi = [0u8; SIFT_BOUND_BYTES];
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_l0_manifest_route_try(
                rel,
                st_routing_mut(st),
                key,
                &mut part_id,
                key_lo.as_mut_ptr(),
                key_hi.as_mut_ptr(),
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        let existing = stage_part_find(st, part_id, &key_lo, &key_hi);
        if !existing.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = existing };
            return Ok(());
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let old = unsafe { sift_r3_mcxt_switch(st_cx(st)) };
        let res = (|| -> Result<*mut CStagePart, SiftError> {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let nparts = unsafe { *st_nparts_mut(st) } as usize;
            let cap_p = st_cap_parts_mut(st);
            let parts_slot = st_parts_slot(st);
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if nparts == unsafe { *cap_p } as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let ncap = if unsafe { *cap_p } > 0 {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    (unsafe { *cap_p }) * 2
                } else {
                    8
                };
                // SAFETY: allocates `ncap` `CStagePart` entries in `st_cx(st)`.
                let np: *mut CStagePart =
                    unsafe { super::stage::rb_alloc_typed(st_cx(st), ncap as usize, false)? };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                if !unsafe { *parts_slot }.is_null() && nparts > 0 {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        ptr::copy_nonoverlapping(*parts_slot, np, nparts);
                        scope_free((*parts_slot).cast());
                    }
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *parts_slot = np;
                    *cap_p = ncap;
                }
            }
            let rb = new_rowbuf(st)?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let p = unsafe { (*parts_slot).add(nparts) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::write_bytes(p.cast::<u8>(), 0, core::mem::size_of::<CStagePart>());
                (*p).part_id = part_id;
                (*p).key_lo = key_lo;
                (*p).key_hi = key_hi;
                (*p).rb = rb;
                (*p).tid_min = u64::MAX;
            }
            Ok(p)
        })();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_mcxt_switch(old) };
        let p = res?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *st_nparts_mut(st) += 1 };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let nparts = unsafe { *st_nparts_mut(st) } as u32;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ht = unsafe { *st_part_htab_slot(st) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mask = unsafe { *st_part_htab_mask_mut(st) };
        if ht.is_null() || nparts * 2 > mask + 1 {
            part_htab_rebuild(st)?;
        } else {
            let mut h = part_home(mask, part_id);
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            while unsafe { *ht.add(h) } != 0 {
                h = (h + 1) & (mask as usize);
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *ht.add(h) = nparts };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_stage_part_changed(st, p);
            *out = p;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_part_trim_tail(
    st: *mut c_void,
    p_ptr: *mut CStagePart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let p = unsafe { &mut *p_ptr };
        let mut eb = SiftErrBuf::zeroed();
        while rb_n(p.rb) > 0
            && p.ndropped > 0
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            && unsafe { sift_r3_l0_bms_is_member(p.dropped, rb_n(p.rb) - 1) }
        {
            let last = rb_n(p.rb) - 1;
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            p.dropped = unsafe { sift_r3_l0_bms_del_member(p.dropped, last) };
            p.ndropped -= 1;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *st_ndropped_mut(st) -= 1 };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_l0_rowbuf_drop_at_try(p.rb, last, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_part_mark_dropped(
    st: *mut c_void,
    p_ptr: *mut CStagePart,
    row_idx: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let p = unsafe { &mut *p_ptr };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let old = unsafe { sift_r3_mcxt_switch(st_cx(st)) };
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_l0_bms_add_member_try(p.dropped, row_idx as c_int, &mut p.dropped, &mut eb)
        };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_mcxt_switch(old) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        p.ndropped += 1;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *st_ndropped_mut(st) += 1 };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_renew_part(
    st: *mut c_void,
    p_ptr: *mut CStagePart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let p = unsafe { &mut *p_ptr };
        let freed = rb_mem_bytes(p.rb);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_r3_l0_rowbuf_free(p.rb);
            sift_r3_l0_mem_release_os(freed);
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let old = unsafe { sift_r3_mcxt_switch(st_cx(st)) };
        let rb = new_rowbuf(st);
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_mcxt_switch(old) };
        p.rb = rb?;
        p.tid_min = u64::MAX;
        p.tid_max = 0;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *st_ndropped_mut(st) -= p.ndropped;
            sift_r3_l0_bms_free(p.dropped);
        }
        p.dropped = ptr::null_mut();
        p.ndropped = 0;
        p.sub_disordered = false;
        p.l0_bounds = CL0Bounds::default();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_stage_part_changed(st, p_ptr);
            sift_stage_tid_invalidate(st);
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_forget_prefix(
    st: *mut c_void,
    p_ptr: *mut CStagePart,
    mut n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        if n == 0 {
            return Ok(());
        }
        let mut dummy = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: drops prefix rows matching callback under `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_l0_rowbuf_drop_if_try(
                    (*p_ptr).rb,
                    prefix_row_cb,
                    (&raw mut n).cast(),
                    &mut dummy,
                    eb,
                )
            }
        })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_stage_part_changed(st, p_ptr);
            sift_stage_tid_invalidate(st);
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_cancel_staged(
    st: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ndels = unsafe { *st_ndels_mut(st) } as usize;
        if ndels == 0 {
            return Ok(());
        }
        let dels = st_dels(st);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut dead: Vec<u64> = (0..ndels).map(|i| unsafe { (*dels.add(i)).tid }).collect();
        dead.sort_unstable();
        let mut ctx = CancelCtx {
            dead,
            hit: vec![false; ndels],
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let nparts = unsafe { *st_nparts_mut(st) } as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let parts = unsafe { *st_parts_slot(st) };
        let mut cancelled: c_int = 0;
        for i in 0..nparts {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let p = unsafe { parts.add(i) };
            let mut drop_n = 0;
            crate::guard::host_try(|eb| {
                // SAFETY: drops cancelled rows under `SIFT_HOST_TRY`.
                unsafe {
                    sift_r3_l0_rowbuf_drop_if_try(
                        (*p).rb,
                        cancel_row_cb,
                        (&raw mut ctx).cast(),
                        &mut drop_n,
                        eb,
                    )
                }
            })?;
            cancelled += drop_n;
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_stage_part_changed(st, p) };
        }
        if cancelled == 0 {
            return Ok(());
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_stage_tid_invalidate(st) };
        let mut kept = 0usize;
        for i in 0..ndels {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let mut d = unsafe { *dels.add(i) };
            let at = ctx.dead.binary_search(&d.tid).ok();
            if at.is_some_and(|idx| ctx.hit[idx]) {
                continue;
            }
            if d.is_update {
                let succ_hit = ctx
                    .dead
                    .binary_search(&d.succ_tid)
                    .ok()
                    .is_some_and(|idx| ctx.hit[idx]);
                d.is_update = !succ_hit;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *dels.add(kept) = d };
            kept += 1;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *st_ndels_mut(st) = kept as c_int };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_queue_update(
    st: *mut c_void,
    pool: *mut c_void,
    mut tid: u64,
    by: CStageBy,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_l0_phase_visit(3) };
        if by.unchanged {
            tid |= UPDATE_UNCHANGED;
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let old = unsafe { sift_r3_mcxt_switch(st_cx(st)) };
        let res = (|| -> Result<(), SiftError> {
            let mut eb = SiftErrBuf::zeroed();
            let head = st_updates_slot(st).cast::<*mut UpdateQueue>();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let mut q = unsafe { *head };
            if q.is_null()
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                || unsafe { (*q).by.cid != by.cid || (*q).by.sub != by.sub || (*q).pos != 0 }
            {
                // SAFETY: allocates zeroed `UpdateQueue` in `st_cx(st)`.
                let nq: *mut UpdateQueue =
                    unsafe { super::stage::rb_alloc_typed(st_cx(st), 1, true)? };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    (*nq).next = q;
                    *head = nq;
                    (*nq).first = tid;
                    (*nq).by = by;
                    (*nq).by.provisional = false;
                    let sm = st_sub_max_mut(st);
                    if by.sub > *sm {
                        *sm = by.sub;
                    }
                }
                q = nq;
            } else {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                if unsafe { (*q).rows }.is_null() {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    let rc = unsafe { sift_r3_l0_spool_pool_try(pool, &mut (*q).rows, &mut eb) };
                    if rc != SiftStatus::Ok {
                        return Err(err_from_buf(rc, &eb));
                    }
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rc = unsafe {
                    sift_r3_l0_spool_write_top_try((*q).rows, (&raw const tid).cast(), 8, &mut eb)
                };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { (*q).n += 1 };
            Ok(())
        })();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_mcxt_switch(old) };
        res
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_take_update(
    st: *mut c_void,
    mut tid: u64,
    by: *mut CStageBy,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ok = take_update(st_updates_slot(st).cast(), &mut tid, unsafe { &mut *by })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = ok };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_pop_update(
    st: *mut c_void,
    tid: *mut u64,
    by: *mut CStageBy,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *tid = 0 };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ok = take_update(st_updates_slot(st).cast(), unsafe { &mut *tid }, unsafe {
            &mut *by
        })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = ok };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stage_drain_updates(
    rel: *mut c_void,
    st: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_l0_phase_visit(5) };
        let head = st_updates_slot(st).cast::<*mut UpdateQueue>();
        if rel.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            while !unsafe { *head }.is_null() {
                drop_updates(head);
            }
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if !unsafe { *head }.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let rc = unsafe { sift_r3_l0_cdi_restore_updates_try(rel, st, &mut eb) };
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stage_updates_end_sub(st: *mut c_void, sub: u32, parent: u32) {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_l0_phase_visit(6) };
    let head = st_updates_slot(st).cast::<*mut UpdateQueue>();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    while !unsafe { *head }.is_null() && unsafe { (**head).by.sub == sub } && parent == 0 {
        drop_updates(head);
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut q = unsafe { *head };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    while !q.is_null() && unsafe { (*q).by.sub == sub } {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            (*q).by.sub = parent;
            q = (*q).next;
        }
    }
}
