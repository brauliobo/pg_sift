use super::*;
use sift_abi::align::align8;
use sift_abi::ffi::CItemPointerData;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::string_info;
struct CvSleepGuard;
impl Drop for CvSleepGuard {
    fn drop(&mut self) {
        unsafe { sift_pg_sys::pg::ConditionVariableCancelSleep() };
    }
}
pub(crate) fn wbuf_arena_put_impl(
    index: &HostRel,
    seg_gen: u64,
    tid: &CItemPointerData,
    xmin: u32,
    vals: Option<&[u8]>,
    limit: usize,
) -> Result<c_int, SiftError> {
    let Some(a) = arena_get()? else {
        return Ok(ARENA_NOT_STORED);
    };
    let payload_len = vals.map_or(0, <[u8]>::len);
    let stored_len = vals.map_or(ARENA_GONE, <[u8]>::len);
    let need = align8(size_of::<ArenaRowC>() + payload_len);
    unsafe {
        if rel_uses_local_bufs(index.as_ptr().cast()) {
            return Ok(ARENA_NOT_STORED);
        }
        if (*a.as_ptr()).slots_max == 0 || need > ARENA_PAGE {
            return Ok(not_stored(a));
        }
        let (loc, indexoid) = rel_loc_and_oid(index);
        loop {
            let Some((mut guard, si)) = slot_enter(a, indexoid, loc, seg_gen, true)? else {
                return Ok(not_stored(a));
            };
            let (done, want_grow, full) = {
                guard.tick += 1;
                guard.slot[si].tick = guard.tick;
                let (_, existing) = slot_probe(&guard, si, *tid, xmin);
                if existing.is_some() {
                    (true, false, slot_full(&guard.slot[si], limit))
                } else if let Some(off) = slot_room(&mut guard, si, need) {
                    let (at, _) = slot_probe(&guard, si, *tid, xmin);
                    let r = row_at(&guard, si, off);
                    *r = ArenaRowC { tid: *tid, pad: 0, xmin, len: stored_len as u32 };
                    if let Some(bytes) = vals
                        && !bytes.is_empty()
                    {
                        sift_pg_base::guard::copy_opt(bytes.as_ptr(), r.add(1) as *mut u8, bytes.len());
                    }
                    *at = (off + 1) as u32;
                    guard.slot[si].bytes = off + need;
                    guard.slot[si].rows += 1;
                    guard.rows_stored += 1;
                    (true, false, slot_full(&guard.slot[si], limit))
                } else {
                    (false, guard.want_grow, false)
                }
            };
            drop(guard);
            if done {
                return Ok(if full { ARENA_FULL } else { ARENA_STORED });
            }
            if !want_grow || !arena_sync(a)? {
                return Ok(not_stored(a));
            }
        }
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_wbuf_arena_put(
    index: *mut HostRel,
    seg_gen: u64,
    tid: &CItemPointerData,
    xmin: u32,
    vals: *const u8,
    len: usize,
    limit: usize,
    out: &mut c_int,
) -> Result<(), SiftError> {
    let (idx, bytes) = unsafe {
        (
            index.as_ref().ok_or_else(|| SiftError::invalid("null index"))?,
            if len == ARENA_GONE { None } else { Some(opt_slice(vals, len)) },
        )
    };
    *out = wbuf_arena_put_impl(idx, seg_gen, tid, xmin, bytes, limit)?;
    Ok(())
}
pub unsafe fn sift_rs_wbuf_arena_full(
    index: *mut HostRel,
    seg_gen: u64,
    limit: usize,
    out: &mut bool,
) -> Result<(), SiftError> {
    let Some(a) = arena_get()? else {
        *out = false;
        return Ok(());
    };
    let (loc, indexoid) = rel_loc_and_oid(unsafe { &*index });
    let mut guard = a.lock();
    *out = slot_find(&mut guard, indexoid, loc, seg_gen, false).is_some_and(|si| slot_full(&guard.slot[si], limit));
    Ok(())
}
pub unsafe fn sift_rs_cwbuf_arena_asked_back(index: *mut HostRel, out: &mut bool) -> Result<(), SiftError> {
    let Some(a) = arena_get()? else {
        *out = false;
        return Ok(());
    };
    let (loc, _) = rel_loc_and_oid(unsafe { &*index });
    let guard = a.lock();
    *out = guard.slot.iter().any(|s| s.used && s.seal_wanted && s.db == loc.db_oid && s.rel == loc.rel_number);
    Ok(())
}
pub unsafe fn sift_rs_cwbuf_arena_drop(index: *mut HostRel, seg_gen: u64) -> Result<(), SiftError> {
    if let Some(a) = arena_get()? {
        let (loc, indexoid) = rel_loc_and_oid(unsafe { &*index });
        {
            let mut guard = a.lock();
            if let Some(si) = slot_find(&mut guard, indexoid, loc, seg_gen, false) {
                slot_release(&mut guard, si);
            }
        }
        arena_trim(a);
    }
    Ok(())
}
pub unsafe fn sift_rs_cwbuf_arena_forget(indexoid: u32, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let Some(a) = arena_get()? else {
                return Ok(());
            };
            let mydb = my_database_id();
            let freed = {
                let mut guard = a.lock();
                let mut any = false;
                for i in 0..ARENA_SLOTS {
                    if guard.slot[i].used && guard.slot[i].db == mydb && guard.slot[i].indexoid == indexoid {
                        slot_release(&mut guard, i);
                        any = true;
                    }
                }
                any
            };
            if freed {
                arena_trim(a);
            }
            Ok(())
        })
    }
}
pub(crate) fn wbuf_arena_read_impl(
    index: &HostRel,
    seg_gen: u64,
    rows: &mut [RefRowC],
    pay: &mut StringInfoDataC,
) -> Result<(), SiftError> {
    if rows.is_empty() {
        return Ok(());
    }
    let Some(a) = arena_get()? else {
        return Ok(());
    };
    let (loc, indexoid) = rel_loc_and_oid(index);
    let mut src = vec![ptr::null::<u8>(); rows.len()];
    let Some((mut guard, si)) = slot_enter(a, indexoid, loc, seg_gen, false)? else {
        return Ok(());
    };
    let (start, mut got) = (pay.len, false);
    unsafe {
        let epoch = {
            guard.tick += 1;
            guard.slot[si].tick = guard.tick;
            let ep = guard.slot[si].epoch;
            for (rr, sp) in rows.iter_mut().zip(src.iter_mut()) {
                if rr.live || rr.gone {
                    continue;
                }
                if let (_, Some(rptr)) = slot_probe(&guard, si, rr.tid, rr.xmin) {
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
            drop(guard);
            ep
        };
        if got {
            for (rr, &sp) in rows.iter_mut().zip(src.iter()) {
                if !rr.got {
                    continue;
                }
                string_info::append(ptr::from_mut(pay).cast(), opt_slice(sp, rr.len))?;
                rr.off = (pay.len as usize) - rr.len;
            }
            let stable = {
                let guard = a.lock();
                guard.slot[si].used && guard.slot[si].epoch == epoch
            };
            for rr in rows.iter_mut() {
                if rr.got {
                    rr.live = stable;
                }
                rr.got = false;
            }
            if !stable {
                pay.len = start;
            }
        }
    }
    Ok(())
}
#[unsafe(export_name = "sift_rs_f1_arena_rebuild_release_cb")]
pub extern "C" fn arena_rebuild_release_cb() {
    let Some(a) = ALOCAL.with(|c| c.borrow().arena) else {
        return;
    };
    let me = my_proc_number();
    {
        let mut guard = a.lock();
        for s in &mut guard.slot {
            if s.rebuilder == me {
                s.rebuilder = -1;
            }
        }
    }
    unsafe { arena_cv_broadcast(a.as_ptr().cast()) };
}
pub(crate) fn wbuf_arena_rebuild_enter_impl(index: &HostRel, seg_gen: u64) -> Result<(c_int, c_int), SiftError> {
    let Some(a) = arena_get()? else {
        return Ok((ARENA_REBUILD_NO_SLOT, -1));
    };
    let (loc, indexoid) = rel_loc_and_oid(index);
    let me = my_proc_number();
    unsafe {
        if rel_uses_local_bufs(index.as_ptr().cast()) {
            return Ok((ARENA_REBUILD_NO_SLOT, -1));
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
        let mut waited = false;
        arena_cv_prepare(a.as_ptr().cast());
        let _cv = CvSleepGuard;
        loop {
            let Some((mut guard, si)) = slot_enter(a, indexoid, loc, seg_gen, true)? else {
                return Ok((ARENA_REBUILD_NO_SLOT, -1));
            };
            let s = &mut guard.slot[si];
            if s.rebuilder == me {
                return Ok((ARENA_REBUILD_NO_SLOT, -1));
            }
            if s.rebuilder < 0 {
                s.rebuilder = me;
                return Ok((if waited { ARENA_REBUILD_WAITED } else { ARENA_REBUILD_OWN }, si as i32));
            }
            drop(guard);
            waited = true;
            arena_cv_sleep_try(a.as_ptr().cast())?;
        }
    }
}
pub(crate) fn wbuf_arena_rebuild_exit_impl(slot: c_int, nrows: u64) {
    if slot < 0 {
        return;
    }
    let Some(a) = ALOCAL.with(|c| c.borrow().arena) else {
        return;
    };
    let me = my_proc_number();
    {
        let mut guard = a.lock();
        if guard.slot[slot as usize].rebuilder == me {
            guard.slot[slot as usize].rebuilder = -1;
        }
        guard.rows_rebuilt += nrows;
    }
    unsafe { arena_cv_broadcast(a.as_ptr().cast()) };
}
pub extern "C" fn sift_cwbuf_arena_gc_wanted() -> bool {
    let (a, gc_stmt) = ALOCAL.with(|c| {
        let st = c.borrow();
        (st.arena, st.gc_statement)
    });
    a.is_some_and(|h| unsafe {
        (*h.as_ptr()).gc_wanted && gc_stmt != sift_pg_sys::pg::GetCurrentStatementStartTimestamp()
    })
}
pub unsafe fn sift_rs_cwbuf_arena_gc() -> Result<(), SiftError> {
    let Some(a) = arena_get()? else {
        return Ok(());
    };
    unsafe {
        let (squeezed, mydb) = {
            let stmt = sift_pg_sys::pg::GetCurrentStatementStartTimestamp();
            ALOCAL.with(|c| c.borrow_mut().gc_statement = stmt);
            let mut guard = a.lock();
            guard.gc_wanted = false;
            let sq = guard.squeezed;
            guard.squeezed = false;
            (sq, my_database_id())
        };
        let (mut own_slot, mut own_tick, mut own_epoch, mut own_oid) = (-1 as c_int, u64::MAX, 0u64, 0u32);
        let (mut other_slot, mut other_tick, mut other_epoch, mut freed) = (-1 as c_int, u64::MAX, 0u64, false);
        for i in 0..ARENA_SLOTS {
            let c = a.lock().slot[i];
            if !c.used {
                continue;
            }
            let alive =
                if c.db == mydb { arena_slot_alive_try(c.indexoid, c.rel, c.seg_gen)? } else { db_exists_try(c.db)? };
            if !alive {
                let mut guard = a.lock();
                if guard.slot[i].used && guard.slot[i].epoch == c.epoch {
                    slot_release(&mut guard, i);
                    freed = true;
                }
            } else if !c.seal_wanted && c.rebuilder < 0 {
                if c.db == mydb && c.tick < own_tick {
                    (own_slot, own_tick, own_epoch, own_oid) = (i as i32, c.tick, c.epoch, c.indexoid);
                } else if c.db != mydb && c.tick < other_tick {
                    (other_slot, other_tick, other_epoch) = (i as i32, c.tick, c.epoch);
                }
            }
        }
        if freed {
            arena_trim(a);
        }
        if freed || !squeezed {
            return Ok(());
        }
        {
            let mut guard = a.lock();
            if own_slot >= 0 && guard.slot[own_slot as usize].used && guard.slot[own_slot as usize].epoch == own_epoch {
                guard.slot[own_slot as usize].seal_wanted = true;
                guard.seals_forced += 1;
            } else if own_slot < 0
                && other_slot >= 0
                && guard.slot[other_slot as usize].used
                && guard.slot[other_slot as usize].epoch == other_epoch
            {
                slot_release(&mut guard, other_slot as usize);
            }
        }
        if own_slot >= 0 {
            arena_gc_seal_try(own_oid)?;
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_col_arena_status_vals(vals: *mut i64, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let Some(a) = arena_get()? else {
                let why = sift_pg_base::cstr::cstr_lossy(crate::host::sift_dsm_why());
                return Err(limit_err(format!("sift: the references of the write buffers are not shared: {why}")));
            };
            let guard = a.lock();
            let (mut used, mut bytes) = (0i64, 0u64);
            for s in &guard.slot {
                used += i64::from(s.used);
                bytes += s.bytes as u64;
            }
            let out = crate::guard::opt_slice_mut(vals, 9);
            out[0] = used;
            out[1] = ARENA_SLOTS as i64;
            out[2] = bytes as i64;
            out[3] = guard.rows_stored as i64;
            out[4] = guard.rows_not_stored as i64;
            out[5] = guard.seals_forced as i64;
            out[6] = guard.rows_rebuilt as i64;
            out[7] = i64::from(guard.nsegs);
            out[8] = ((i64::from(guard.nsegs) * (ARENA_SEG_PAGES as i64)) - i64::from(guard.pages_free))
                * (ARENA_PAGE as i64);
            Ok(())
        })
    }
}
pub unsafe fn sift_rs_wbuf_arena_test_slots(n: c_int) -> Result<(), SiftError> {
    if let Some(a) = arena_get()? {
        a.lock().slots_max = n.min(ARENA_SLOTS as i32);
    }
    Ok(())
}
