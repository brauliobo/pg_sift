use super::*;
use sift_abi::align::align8;
use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
use sift_pg_base::host_result;

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn wbuf_arena_put_impl(
    index: *mut sift_abi::HostRel,
    seg_gen: u64,
    tid: &CItemPointerData,
    xmin: u32,
    vals: *const u8,
    len: usize,
    limit: usize,
) -> Result<c_int, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let a = arena_get()?;
        if a.is_null() || rel_uses_local_bufs(index.cast()) {
            return Ok(ARENA_NOT_STORED);
        }
        let payload_len = if len == ARENA_GONE { 0 } else { len };
        let need = align8(size_of::<ArenaRowC>() + payload_len);
        if (*a).slots_max == 0 || need > ARENA_PAGE {
            return Ok(not_stored(a));
        }
        let mut loc = CRelFileLocator::default();
        let indexoid = {
            rel_locator(index.cast(), &mut loc);
            crate::col::pg_prim::sift_cpg_rel_oid(index)
        };
        loop {
            let Some(si) = slot_enter(a, indexoid, loc, seg_gen, true)? else {
                return Ok(not_stored(a));
            };
            let (done, want_grow, full) = {
                let aref = &mut *a;
                aref.tick += 1;
                aref.slot[si].tick = aref.tick;
                let (_, existing) = slot_probe(aref, si, *tid, xmin);
                if existing.is_some() {
                    (true, false, slot_full(&aref.slot[si], limit))
                } else if let Some(off) = slot_room(aref, si, need) {
                    let (at, _) = slot_probe(aref, si, *tid, xmin);
                    let r = row_at(aref, si, off);
                    *r = ArenaRowC {
                        tid: *tid,
                        pad: 0,
                        xmin,
                        len: len as u32,
                    };
                    if len != ARENA_GONE && len > 0 {
                        ptr::copy_nonoverlapping(vals, r.add(1) as *mut u8, len);
                    }
                    *at = (off + 1) as u32;
                    aref.slot[si].bytes = off + need;
                    aref.slot[si].rows += 1;
                    aref.rows_stored += 1;
                    (true, false, slot_full(&aref.slot[si], limit))
                } else {
                    (false, aref.want_grow, false)
                }
            };
            arena_spin_release(a.cast());
            if done {
                return Ok(if full { ARENA_FULL } else { ARENA_STORED });
            }
            if !want_grow || !arena_sync(a)? {
                return Ok(not_stored(a));
            }
        }
    }
}

/// C-ABI FFI entrypoint for `wbuf_arena_put`.
///
/// # Safety
/// Caller must pass valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_wbuf_arena_put(
    index: *mut sift_abi::HostRel,
    seg_gen: u64,
    tid: *const CItemPointerData,
    xmin: u32,
    vals: *const u8,
    len: usize,
    limit: usize,
    out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller provides valid pointers.
    let r = unsafe { wbuf_arena_put_impl(index, seg_gen, &*tid, xmin, vals, len, limit)? };
    // SAFETY: `out` is valid.
    unsafe { *out = r };
    Ok(())
}

/// C-ABI FFI entrypoint for `wbuf_arena_full`.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_wbuf_arena_full(
    index: *mut sift_abi::HostRel,
    seg_gen: u64,
    limit: usize,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let a = arena_get()?;
        if a.is_null() {
            *out = false;
            return Ok(());
        }
        let mut loc = CRelFileLocator::default();
        let indexoid = {
            rel_locator(index.cast(), &mut loc);
            crate::col::pg_prim::sift_cpg_rel_oid(index)
        };
        let full = {
            arena_spin_acquire(a.cast());
            let aref = &mut *a;
            let f = slot_find(aref, indexoid, loc, seg_gen, false)
                .is_some_and(|si| slot_full(&aref.slot[si], limit));
            arena_spin_release(a.cast());
            f
        };
        *out = full;
        Ok(())
    }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_arena_asked_back`.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_cwbuf_arena_asked_back(
    index: *mut sift_abi::HostRel,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let a = arena_get()?;
        if a.is_null() {
            *out = false;
            return Ok(());
        }
        let mut loc = CRelFileLocator::default();
        rel_locator(index.cast(), &mut loc);
        let asked = {
            arena_spin_acquire(a.cast());
            let mut found = false;
            for s in &(*a).slot {
                if s.used && s.seal_wanted && s.db == loc.db_oid && s.rel == loc.rel_number {
                    found = true;
                }
            }
            arena_spin_release(a.cast());
            found
        };
        *out = asked;
        Ok(())
    }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_arena_drop`.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_cwbuf_arena_drop(
    index: *mut sift_abi::HostRel,
    seg_gen: u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let a = arena_get()?;
        if a.is_null() {
            return Ok(());
        }
        let mut loc = CRelFileLocator::default();
        let indexoid = {
            rel_locator(index.cast(), &mut loc);
            crate::col::pg_prim::sift_cpg_rel_oid(index)
        };

        arena_spin_acquire(a.cast());
        let aref = &mut *a;
        if let Some(si) = slot_find(aref, indexoid, loc, seg_gen, false) {
            slot_release(aref, si);
        }
        arena_spin_release(a.cast());
        arena_trim(a);

        Ok(())
    }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_arena_forget`.
///
/// # Safety
/// `err` must be valid.
pub unsafe fn sift_rs_cwbuf_arena_forget(indexoid: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let _f = || {
        let a = arena_get()?;
        if a.is_null() {
            return Ok(());
        }
        let mydb = my_database_id();
        // SAFETY: releases matching slots under spinlock.
        let freed = unsafe {
            arena_spin_acquire(a.cast());
            let aref = &mut *a;
            let mut any = false;
            for i in 0..ARENA_SLOTS {
                if aref.slot[i].used && aref.slot[i].db == mydb && aref.slot[i].indexoid == indexoid
                {
                    slot_release(aref, i);
                    any = true;
                }
            }
            arena_spin_release(a.cast());
            any
        };
        if freed {
            // SAFETY: trims idle segments outside spinlock.
            unsafe { arena_trim(a) };
        }
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}

pub(crate) unsafe fn wbuf_arena_read_impl(
    index: *mut sift_abi::HostRel,
    seg_gen: u64,
    rows: *mut RefRowC,
    n: c_int,
    pay: *mut StringInfoDataC,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if n <= 0 {
            return Ok(());
        }
        let a = arena_get()?;
        if a.is_null() {
            return Ok(());
        }
        let mut loc = CRelFileLocator::default();
        let indexoid = {
            rel_locator(index.cast(), &mut loc);
            crate::col::pg_prim::sift_cpg_rel_oid(index)
        };
        let cnt = n as usize;
        let mut src = vec![ptr::null::<u8>(); cnt];
        let Some(si) = slot_enter(a, indexoid, loc, seg_gen, false)? else {
            return Ok(());
        };
        let start = (*pay).len;
        let mut got = false;
        let epoch = {
            let aref = &mut *a;
            aref.tick += 1;
            aref.slot[si].tick = aref.tick;
            let ep = aref.slot[si].epoch;
            for (i, sp) in src.iter_mut().enumerate().take(cnt) {
                let rr = &mut *rows.add(i);
                if rr.live || rr.gone {
                    continue;
                }
                if let (_, Some(rptr)) = slot_probe(aref, si, rr.tid, rr.xmin) {
                    let r = &*rptr;
                    if (r.len as usize) == ARENA_GONE {
                        rr.gone = true;
                    } else {
                        *sp = rptr.add(1) as *const u8;
                        rr.len = r.len as usize;
                        rr.got = true;
                        got = true;
                    }
                }
            }
            arena_spin_release(a.cast());
            ep
        };
        if got {
            for (i, &sp) in src.iter().enumerate().take(cnt) {
                let rr = &mut *rows.add(i);
                if !rr.got {
                    continue;
                }
                host_result!(sift_host_stringinfo_append(pay.cast(), sp, rr.len))?;
                rr.off = ((*pay).len as usize) - rr.len;
            }
            let stable = {
                arena_spin_acquire(a.cast());
                let ok = (*a).slot[si].used && (*a).slot[si].epoch == epoch;
                arena_spin_release(a.cast());
                ok
            };
            for i in 0..cnt {
                let rr = &mut *rows.add(i);
                if rr.got {
                    rr.live = stable;
                }
                rr.got = false;
            }
            if !stable {
                (*pay).len = start;
            }
        }
        Ok(())
    }
}

/// Exit callback clearing any arena rebuild lock held by this backend.
#[unsafe(export_name = "sift_rs_f1_arena_rebuild_release_cb")]
pub extern "C" fn arena_rebuild_release_cb() {
    let a = ALOCAL.with(|c| c.borrow().arena);
    if a.is_null() {
        return;
    }
    // SAFETY: clears `rebuilder == MyProcNumber` under spinlock and broadcasts CV.
    unsafe {
        let me = my_proc_number();
        arena_spin_acquire(a.cast());
        for s in &mut (*a).slot {
            if s.rebuilder == me {
                s.rebuilder = -1;
            }
        }
        arena_spin_release(a.cast());
        arena_cv_broadcast(a.cast());
    }
}

pub(crate) unsafe fn wbuf_arena_rebuild_enter_impl(
    index: *mut sift_abi::HostRel,
    seg_gen: u64,
    slot_out: &mut c_int,
) -> Result<c_int, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *slot_out = -1;
        let a = arena_get()?;
        if a.is_null() || rel_uses_local_bufs(index.cast()) {
            return Ok(ARENA_REBUILD_NO_SLOT);
        }
        let reg = ALOCAL.with(|c| {
            let mut st = c.borrow_mut();
            let was = st.registered;
            st.registered = true;
            was
        });
        if !reg {
            arena_register_exit();
        }
        let mut loc = CRelFileLocator::default();
        let (indexoid, me) = {
            rel_locator(index.cast(), &mut loc);
            (
                crate::col::pg_prim::sift_cpg_rel_oid(index),
                my_proc_number(),
            )
        };
        let mut waited = false;
        let mut eb = SiftErrBuf::zeroed();
        arena_cv_prepare(a.cast());
        let res = loop {
            let si_res = slot_enter(a, indexoid, loc, seg_gen, true);
            let si_opt = match si_res {
                Ok(v) => v,
                Err(e) => {
                    crate::leaf::write_buffer_hooks::ConditionVariableCancelSleep();
                    return Err(e);
                }
            };
            let Some(si) = si_opt else {
                break ARENA_REBUILD_NO_SLOT;
            };
            let action = {
                let s = &mut (*a).slot[si];
                if s.rebuilder == me {
                    arena_spin_release(a.cast());
                    0
                } else if s.rebuilder < 0 {
                    s.rebuilder = me;
                    *slot_out = si as c_int;
                    arena_spin_release(a.cast());
                    1
                } else {
                    arena_spin_release(a.cast());
                    2
                }
            };
            if action == 0 {
                break ARENA_REBUILD_NO_SLOT;
            }
            if action == 1 {
                break if waited {
                    ARENA_REBUILD_WAITED
                } else {
                    ARENA_REBUILD_OWN
                };
            }
            waited = true;
            let st = arena_cv_sleep_try(a.cast(), &mut eb);
            if !st.is_ok() {
                crate::leaf::write_buffer_hooks::ConditionVariableCancelSleep();
                return Err(err_from_buf(st, &eb));
            }
        };
        crate::leaf::write_buffer_hooks::ConditionVariableCancelSleep();
        Ok(res)
    }
}

pub(crate) fn wbuf_arena_rebuild_exit_impl(slot: c_int, nrows: u64) {
    if slot < 0 {
        return;
    }
    let a = ALOCAL.with(|c| c.borrow().arena);
    if a.is_null() {
        return;
    }
    // SAFETY: clears rebuild ownership under spinlock and broadcasts CV.
    unsafe {
        let me = my_proc_number();
        arena_spin_acquire(a.cast());
        if (*a).slot[slot as usize].rebuilder == me {
            (*a).slot[slot as usize].rebuilder = -1;
        }
        (*a).rows_rebuilt += nrows;
        arena_spin_release(a.cast());
        arena_cv_broadcast(a.cast());
    }
}

/// Direct infallible C-ABI export of `sift_cwbuf_arena_gc_wanted`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_cwbuf_arena_gc_wanted() -> bool {
    let (a, gc_stmt) = ALOCAL.with(|c| {
        let st = c.borrow();
        (st.arena, st.gc_statement)
    });
    if a.is_null() {
        return false;
    }
    // SAFETY: reads `a->gc_wanted` and current statement start timestamp.
    unsafe {
        (*a).gc_wanted
            && gc_stmt != crate::leaf::write_buffer_hooks::GetCurrentStatementStartTimestamp()
    }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_arena_gc`.
///
/// # Safety
/// must be valid.
pub unsafe fn sift_rs_cwbuf_arena_gc() -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let a = arena_get()?;
        if a.is_null() {
            return Ok(());
        }
        let (squeezed, mydb) = {
            let stmt = crate::leaf::write_buffer_hooks::GetCurrentStatementStartTimestamp();
            ALOCAL.with(|c| c.borrow_mut().gc_statement = stmt);
            arena_spin_acquire(a.cast());
            (*a).gc_wanted = false;
            let sq = (*a).squeezed;
            (*a).squeezed = false;
            arena_spin_release(a.cast());
            (sq, my_database_id())
        };
        let mut own_slot: c_int = -1;
        let mut own_tick = u64::MAX;
        let mut own_epoch = 0u64;
        let mut own_oid = 0u32;
        let mut other_slot: c_int = -1;
        let mut other_tick = u64::MAX;
        let mut other_epoch = 0u64;
        let mut freed = false;
        let mut eb = SiftErrBuf::zeroed();

        for i in 0..ARENA_SLOTS {
            let c = {
                arena_spin_acquire(a.cast());
                let copy = (*a).slot[i];
                arena_spin_release(a.cast());
                copy
            };
            if !c.used {
                continue;
            }
            let mut alive = false;
            let st = if c.db == mydb {
                arena_slot_alive_try(c.indexoid, c.rel, c.seg_gen, &mut alive, &mut eb)
            } else {
                db_exists_try(c.db, &mut alive, &mut eb)
            };
            if !st.is_ok() {
                return Err(err_from_buf(st, &eb));
            }
            if !alive {
                arena_spin_acquire(a.cast());
                if (*a).slot[i].used && (*a).slot[i].epoch == c.epoch {
                    slot_release(&mut *a, i);
                    freed = true;
                }
                arena_spin_release(a.cast());
            } else if !c.seal_wanted && c.rebuilder < 0 {
                if c.db == mydb {
                    if c.tick < own_tick {
                        own_slot = i as c_int;
                        own_tick = c.tick;
                        own_epoch = c.epoch;
                        own_oid = c.indexoid;
                    }
                } else if c.tick < other_tick {
                    other_slot = i as c_int;
                    other_tick = c.tick;
                    other_epoch = c.epoch;
                }
            }
        }
        if freed {
            arena_trim(a);
        }
        if freed || !squeezed {
            return Ok(());
        }

        arena_spin_acquire(a.cast());
        let aref = &mut *a;
        if own_slot >= 0
            && aref.slot[own_slot as usize].used
            && aref.slot[own_slot as usize].epoch == own_epoch
        {
            aref.slot[own_slot as usize].seal_wanted = true;
            aref.seals_forced += 1;
        } else if own_slot < 0
            && other_slot >= 0
            && aref.slot[other_slot as usize].used
            && aref.slot[other_slot as usize].epoch == other_epoch
        {
            slot_release(aref, other_slot as usize);
        }
        arena_spin_release(a.cast());

        if own_slot >= 0 {
            arena_gc_seal_try(own_oid)?;
        }
        Ok(())
    }
}

/// C-ABI FFI entrypoint for `sift_col_arena_status` stats collection.
///
/// # Safety
/// `vals` must point to 9 writable `i64` slots; `err` must be valid.
pub unsafe fn sift_rs_col_arena_status_vals(vals: *mut i64, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let a = arena_get()?;
            if a.is_null() {
                let why = CStr::from_ptr(crate::host::sift_dsm_why()).to_string_lossy();
                return Err(limit_err(format!(
                    "sift: the references of the write buffers are not shared: {why}"
                )));
            }

            arena_spin_acquire(a.cast());
            let aref = &*a;
            let mut used: i64 = 0;
            let mut bytes: u64 = 0;
            for s in &aref.slot {
                if s.used {
                    used += 1;
                }
                bytes += s.bytes as u64;
            }
            let out = core::slice::from_raw_parts_mut(vals, 9);
            out[0] = used;
            out[1] = ARENA_SLOTS as i64;
            out[2] = bytes as i64;
            out[3] = aref.rows_stored as i64;
            out[4] = aref.rows_not_stored as i64;
            out[5] = aref.seals_forced as i64;
            out[6] = aref.rows_rebuilt as i64;
            out[7] = i64::from(aref.nsegs);
            out[8] = ((i64::from(aref.nsegs) * (ARENA_SEG_PAGES as i64))
                - i64::from(aref.pages_free))
                * (ARENA_PAGE as i64);
            arena_spin_release(a.cast());

            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

/// C-ABI FFI entrypoint for `wbuf_arena_test_slots` (testing builds).
///
/// # Safety
/// must be valid.
pub unsafe fn sift_rs_wbuf_arena_test_slots(n: c_int) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let a = arena_get()?;
        if !a.is_null() {
            arena_spin_acquire(a.cast());
            (*a).slots_max = n.min(ARENA_SLOTS as c_int);
            arena_spin_release(a.cast());
        }
        Ok(())
    }
}
