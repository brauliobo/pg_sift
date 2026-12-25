use super::*;
use crate::guard::host_try;
use sift_abi::align::align8;
use sift_abi::ffi::CItemPointerData;
use sift_abi::ffi::CRelFileLocator;

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn wbuf_arena_put_impl(
    index: *mut c_void,
    seg_gen: u64,
    tid: &CItemPointerData,
    xmin: u32,
    vals: *const u8,
    len: usize,
    limit: usize,
) -> Result<c_int, SiftError> {
    // SAFETY: gets shared arena pointer.
    let a = unsafe { arena_get()? };
    // SAFETY: checks local-buffer relation flag.
    if a.is_null() || unsafe { r3_b_rel_uses_local_bufs(index) } {
        return Ok(ARENA_NOT_STORED);
    }
    let payload_len = if len == ARENA_GONE { 0 } else { len };
    let need = align8(size_of::<ArenaRowC>() + payload_len);
    // SAFETY: reads `slots_max`.
    if unsafe { (*a).slots_max } == 0 || need > ARENA_PAGE {
        // SAFETY: counts not_stored.
        return Ok(unsafe { not_stored(a) });
    }
    let mut loc = CRelFileLocator::default();
    // SAFETY: reads `index` relid and locator.
    let indexoid = unsafe {
        r3_b_rel_locator(index, &mut loc);
        r3_a_rel_oid(index)
    };
    loop {
        // SAFETY: enters slot holding spinlock on `Some(si)`.
        let Some(si) = (unsafe { slot_enter(a, indexoid, loc, seg_gen, true)? }) else {
            // SAFETY: counts not_stored.
            return Ok(unsafe { not_stored(a) });
        };
        // SAFETY: holds spinlock while probing and inserting.
        let (done, want_grow, full) = unsafe {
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
        // SAFETY: always releases spinlock.
        unsafe { r3_b_arena_spin_release(a.cast()) };
        if done {
            return Ok(if full { ARENA_FULL } else { ARENA_STORED });
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `arena_sync`.
        if !want_grow || !unsafe { arena_sync(a)? } {
            // SAFETY: counts not_stored.
            return Ok(unsafe { not_stored(a) });
        }
    }
}

/// C-ABI FFI entrypoint for `wbuf_arena_put`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_wbuf_arena_put(
    index: *mut c_void,
    seg_gen: u64,
    tid: *const CItemPointerData,
    xmin: u32,
    vals: *const u8,
    len: usize,
    limit: usize,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let r = unsafe { wbuf_arena_put_impl(index, seg_gen, &*tid, xmin, vals, len, limit)? };
        // SAFETY: `out` is valid.
        unsafe { *out = r };
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `wbuf_arena_full`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_wbuf_arena_full(
    index: *mut c_void,
    seg_gen: u64,
    limit: usize,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: gets arena pointer.
        let a = unsafe { arena_get()? };
        if a.is_null() {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        let mut loc = CRelFileLocator::default();
        // SAFETY: reads locator and relid.
        let indexoid = unsafe {
            r3_b_rel_locator(index, &mut loc);
            r3_a_rel_oid(index)
        };
        // SAFETY: probes slot under spinlock.
        let full = unsafe {
            r3_b_arena_spin_acquire(a.cast());
            let aref = &mut *a;
            let f = slot_find(aref, indexoid, loc, seg_gen, false)
                .is_some_and(|si| slot_full(&aref.slot[si], limit));
            r3_b_arena_spin_release(a.cast());
            f
        };
        // SAFETY: `out` is valid.
        unsafe { *out = full };
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_cwbuf_arena_asked_back`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_arena_asked_back(
    index: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: gets arena pointer.
        let a = unsafe { arena_get()? };
        if a.is_null() {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        let mut loc = CRelFileLocator::default();
        // SAFETY: reads `index->rd_locator`.
        unsafe { r3_b_rel_locator(index, &mut loc) };
        // SAFETY: scans slots under spinlock.
        let asked = unsafe {
            r3_b_arena_spin_acquire(a.cast());
            let mut found = false;
            for s in &(*a).slot {
                if s.used && s.seal_wanted && s.db == loc.db_oid && s.rel == loc.rel_number {
                    found = true;
                }
            }
            r3_b_arena_spin_release(a.cast());
            found
        };
        // SAFETY: `out` is valid.
        unsafe { *out = asked };
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_cwbuf_arena_drop`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_arena_drop(
    index: *mut c_void,
    seg_gen: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: gets arena pointer.
        let a = unsafe { arena_get()? };
        if a.is_null() {
            return Ok(());
        }
        let mut loc = CRelFileLocator::default();
        // SAFETY: reads locator and relid.
        let indexoid = unsafe {
            r3_b_rel_locator(index, &mut loc);
            r3_a_rel_oid(index)
        };
        // SAFETY: releases slot under spinlock, then trims idle segments.
        unsafe {
            r3_b_arena_spin_acquire(a.cast());
            let aref = &mut *a;
            if let Some(si) = slot_find(aref, indexoid, loc, seg_gen, false) {
                slot_release(aref, si);
            }
            r3_b_arena_spin_release(a.cast());
            arena_trim(a);
        }
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_cwbuf_arena_forget`.
///
/// # Safety
/// `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_arena_forget(
    indexoid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: gets arena pointer.
        let a = unsafe { arena_get()? };
        if a.is_null() {
            return Ok(());
        }
        // SAFETY: reads `MyDatabaseId`.
        let mydb = unsafe { r3_b_my_database_id() };
        // SAFETY: releases matching slots under spinlock.
        let freed = unsafe {
            r3_b_arena_spin_acquire(a.cast());
            let aref = &mut *a;
            let mut any = false;
            for i in 0..ARENA_SLOTS {
                if aref.slot[i].used && aref.slot[i].db == mydb && aref.slot[i].indexoid == indexoid
                {
                    slot_release(aref, i);
                    any = true;
                }
            }
            r3_b_arena_spin_release(a.cast());
            any
        };
        if freed {
            // SAFETY: trims idle segments outside spinlock.
            unsafe { arena_trim(a) };
        }
        Ok(())
    })
}

pub(crate) unsafe fn wbuf_arena_read_impl(
    index: *mut c_void,
    seg_gen: u64,
    rows: *mut RefRowC,
    n: c_int,
    pay: *mut StringInfoDataC,
) -> Result<(), SiftError> {
    if n <= 0 {
        return Ok(());
    }
    // SAFETY: gets arena pointer.
    let a = unsafe { arena_get()? };
    if a.is_null() {
        return Ok(());
    }
    let mut loc = CRelFileLocator::default();
    // SAFETY: reads locator and relid.
    let indexoid = unsafe {
        r3_b_rel_locator(index, &mut loc);
        r3_a_rel_oid(index)
    };
    let cnt = n as usize;
    let mut src = vec![ptr::null::<u8>(); cnt];
    // SAFETY: enters slot holding spinlock on `Some(si)`.
    let Some(si) = (unsafe { slot_enter(a, indexoid, loc, seg_gen, false)? }) else {
        return Ok(());
    };
    // SAFETY: reads `pay->len`.
    let start = unsafe { (*pay).len };
    let mut got = false;
    // SAFETY: probes all rows under spinlock.
    let epoch = unsafe {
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
        r3_b_arena_spin_release(a.cast());
        ep
    };
    if got {
        for (i, &sp) in src.iter().enumerate().take(cnt) {
            // SAFETY: `i < cnt`.
            let rr = unsafe { &mut *rows.add(i) };
            if !rr.got {
                continue;
            }
            // SAFETY: appends payload bytes to `pay` via `SIFT_HOST_TRY`.
            host_try(|eb| unsafe { sift_host_stringinfo_append(pay.cast(), sp, rr.len, eb) })?;
            // SAFETY: `pay` is valid.
            rr.off = (unsafe { (*pay).len } as usize) - rr.len;
        }
        // SAFETY: verifies epoch remained unchanged during lockless copy.
        let stable = unsafe {
            r3_b_arena_spin_acquire(a.cast());
            let ok = (*a).slot[si].used && (*a).slot[si].epoch == epoch;
            r3_b_arena_spin_release(a.cast());
            ok
        };
        for i in 0..cnt {
            // SAFETY: `i < cnt`.
            let rr = unsafe { &mut *rows.add(i) };
            if rr.got {
                rr.live = stable;
            }
            rr.got = false;
        }
        if !stable {
            // SAFETY: rewinds `pay->len`.
            unsafe { (*pay).len = start };
        }
    }
    Ok(())
}

/// Exit callback clearing any arena rebuild lock held by this backend.
#[unsafe(no_mangle)]
pub extern "C" fn r3_b_arena_rebuild_release_cb() {
    let a = ALOCAL.with(|c| c.borrow().arena);
    if a.is_null() {
        return;
    }
    // SAFETY: clears `rebuilder == MyProcNumber` under spinlock and broadcasts CV.
    unsafe {
        let me = r3_b_my_proc_number();
        r3_b_arena_spin_acquire(a.cast());
        for s in &mut (*a).slot {
            if s.rebuilder == me {
                s.rebuilder = -1;
            }
        }
        r3_b_arena_spin_release(a.cast());
        r3_b_arena_cv_broadcast(a.cast());
    }
}

pub(crate) unsafe fn wbuf_arena_rebuild_enter_impl(
    index: *mut c_void,
    seg_gen: u64,
    slot_out: &mut c_int,
) -> Result<c_int, SiftError> {
    *slot_out = -1;
    // SAFETY: gets arena pointer.
    let a = unsafe { arena_get()? };
    // SAFETY: checks local-buffer relation flag.
    if a.is_null() || unsafe { r3_b_rel_uses_local_bufs(index) } {
        return Ok(ARENA_REBUILD_NO_SLOT);
    }
    let reg = ALOCAL.with(|c| {
        let mut st = c.borrow_mut();
        let was = st.registered;
        st.registered = true;
        was
    });
    if !reg {
        // SAFETY: registers before_shmem_exit callback once per backend.
        unsafe { r3_b_arena_register_exit() };
    }
    let mut loc = CRelFileLocator::default();
    // SAFETY: reads locator, relid, and MyProcNumber.
    let (indexoid, me) = unsafe {
        r3_b_rel_locator(index, &mut loc);
        (r3_a_rel_oid(index), r3_b_my_proc_number())
    };
    let mut waited = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: prepares CV sleep.
    unsafe { r3_b_arena_cv_prepare(a.cast()) };
    let res = loop {
        // SAFETY: enters slot holding spinlock on `Some(si)`.
        let si_res = unsafe { slot_enter(a, indexoid, loc, seg_gen, true) };
        let si_opt = match si_res {
            Ok(v) => v,
            Err(e) => {
                // SAFETY: cancels CV sleep before returning error.
                unsafe { r3_b_arena_cv_cancel() };
                return Err(e);
            }
        };
        let Some(si) = si_opt else {
            break ARENA_REBUILD_NO_SLOT;
        };
        // SAFETY: checks `rebuilder` under spinlock.
        let action = unsafe {
            let s = &mut (*a).slot[si];
            if s.rebuilder == me {
                r3_b_arena_spin_release(a.cast());
                0
            } else if s.rebuilder < 0 {
                s.rebuilder = me;
                *slot_out = si as c_int;
                r3_b_arena_spin_release(a.cast());
                1
            } else {
                r3_b_arena_spin_release(a.cast());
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
        // SAFETY: sleeps on CV via `SIFT_HOST_TRY`.
        let st = unsafe { r3_b_arena_cv_sleep_try(a.cast(), &mut eb) };
        if !st.is_ok() {
            // SAFETY: cancels CV sleep before returning error.
            unsafe { r3_b_arena_cv_cancel() };
            return Err(err_from_buf(st, &eb));
        }
    };
    // SAFETY: cancels CV sleep on exit.
    unsafe { r3_b_arena_cv_cancel() };
    Ok(res)
}

pub(crate) unsafe fn wbuf_arena_rebuild_exit_impl(slot: c_int, nrows: u64) {
    if slot < 0 {
        return;
    }
    let a = ALOCAL.with(|c| c.borrow().arena);
    if a.is_null() {
        return;
    }
    // SAFETY: clears rebuild ownership under spinlock and broadcasts CV.
    unsafe {
        let me = r3_b_my_proc_number();
        r3_b_arena_spin_acquire(a.cast());
        if (*a).slot[slot as usize].rebuilder == me {
            (*a).slot[slot as usize].rebuilder = -1;
        }
        (*a).rows_rebuilt += nrows;
        r3_b_arena_spin_release(a.cast());
        r3_b_arena_cv_broadcast(a.cast());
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
    unsafe { (*a).gc_wanted && gc_stmt != r3_b_stmt_start_ts() }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_arena_gc`.
///
/// # Safety
/// `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_arena_gc(err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: gets arena pointer.
        let a = unsafe { arena_get()? };
        if a.is_null() {
            return Ok(());
        }
        // SAFETY: records current statement timestamp and reads/clears GC flags.
        let (squeezed, mydb) = unsafe {
            let stmt = r3_b_stmt_start_ts();
            ALOCAL.with(|c| c.borrow_mut().gc_statement = stmt);
            r3_b_arena_spin_acquire(a.cast());
            (*a).gc_wanted = false;
            let sq = (*a).squeezed;
            (*a).squeezed = false;
            r3_b_arena_spin_release(a.cast());
            (sq, r3_b_my_database_id())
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
            // SAFETY: snapshots slot `i` under spinlock.
            let c = unsafe {
                r3_b_arena_spin_acquire(a.cast());
                let copy = (*a).slot[i];
                r3_b_arena_spin_release(a.cast());
                copy
            };
            if !c.used {
                continue;
            }
            let mut alive = false;
            let st = if c.db == mydb {
                // SAFETY: checks whether write buffer still exists via `SIFT_HOST_TRY`.
                unsafe {
                    r3_b_arena_slot_alive_try(c.indexoid, c.rel, c.seg_gen, &mut alive, &mut eb)
                }
            } else {
                // SAFETY: checks database syscache via `SIFT_HOST_TRY`.
                unsafe { r3_b_db_exists_try(c.db, &mut alive, &mut eb) }
            };
            if !st.is_ok() {
                return Err(err_from_buf(st, &eb));
            }
            if !alive {
                // SAFETY: releases dead slot if epoch unchanged.
                unsafe {
                    r3_b_arena_spin_acquire(a.cast());
                    if (*a).slot[i].used && (*a).slot[i].epoch == c.epoch {
                        slot_release(&mut *a, i);
                        freed = true;
                    }
                    r3_b_arena_spin_release(a.cast());
                }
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
            // SAFETY: trims idle segments.
            unsafe { arena_trim(a) };
        }
        if freed || !squeezed {
            return Ok(());
        }
        // SAFETY: marks victim slot or releases other DB slot under spinlock.
        unsafe {
            r3_b_arena_spin_acquire(a.cast());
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
            r3_b_arena_spin_release(a.cast());
        }
        if own_slot >= 0 {
            // SAFETY: conditionally seals victim buffer via `SIFT_HOST_TRY`.
            host_try(|eb| unsafe { r3_b_arena_gc_seal_try(own_oid, eb) })?;
        }
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_col_arena_status` stats collection.
///
/// # Safety
/// `vals` must point to 9 writable `i64` slots; `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_arena_status_vals(
    vals: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: gets arena pointer.
        let a = unsafe { arena_get()? };
        if a.is_null() {
            // SAFETY: reads `sift_dsm_why()`.
            let why = unsafe { CStr::from_ptr(r3_b_dsm_why()).to_string_lossy() };
            return Err(limit_err(format!(
                "sift: the references of the write buffers are not shared: {why}"
            )));
        }
        // SAFETY: reads counters under spinlock.
        unsafe {
            r3_b_arena_spin_acquire(a.cast());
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
            r3_b_arena_spin_release(a.cast());
        }
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `wbuf_arena_test_slots` (testing builds).
///
/// # Safety
/// `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_wbuf_arena_test_slots(
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: gets arena pointer and updates `slots_max` under spinlock.
        let a = unsafe { arena_get()? };
        if !a.is_null() {
            // SAFETY: acquires/releases spinlock.
            unsafe {
                r3_b_arena_spin_acquire(a.cast());
                (*a).slots_max = n.min(ARENA_SLOTS as c_int);
                r3_b_arena_spin_release(a.cast());
            }
        }
        Ok(())
    })
}
