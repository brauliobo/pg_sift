//! Escalation lock promotion, intention acquisition, 2PC pre-prepare, and xact-end
//! for `src/table/f2/lock/esc.c`.

use core::ffi::{c_int, c_void};

use sift_shm::RelFileLocator;

use crate::c_host::{sift_host_check_interrupts, sift_host_limit_get};
use crate::guard::host_try;
use crate::r3_tbl2_ffi::lock_esc::{
    CSiftEscModes, DirOp, ESC, GetCurrentSubTransactionId, GetCurrentTransactionId, LocalLock,
    NO_LOCK, ROW_SHARE_LOCK, SHARE_LOCK, SIFT_ESC_PART_ALL, SIFT_F2_ROW_2PC_LOCK_BLKNO,
    SIFT_F2_SPLIT_LOCK_BLKNO, SIFT_ROWLOCK_PART_TO_REL_AT, SIFT_ROWLOCK_REL_ROW_CAP,
    SIFT_ROWLOCK_RETRY_ROWS, SIFT_TOUCHED_CHUNK_ROWS, SIFT_TOUCHED_ROW_BYTES, attach_shm_impl,
    block_of, coarse_modes, conflicting_xid, dir_apply, dir_arg_of, ensure_lock, intent_modes,
    key_block_of, note_transition, sift_cache_limit_bytes, sift_esc_coarse_enter,
    sift_esc_coarse_leave, sift_esc_dir_cap, sift_esc_stripe_of, sift_fast_intent_conflict,
    sift_fast_intent_release_all, sift_fast_intent_restore, sift_fast_intent_set,
    sift_r3_esc_backend_cache_kb, sift_r3_esc_dir_overflow_inc_and_log,
    sift_r3_esc_max_locks_per_xact, sift_r3_esc_page_lock_try, sift_r3_esc_page_unlock,
    sift_r3_esc_prepared_epoch_inc, sift_r3_esc_rel_ids, sift_r3_esc_release_cb_try,
    sift_r3_esc_reset_txn_cx, sift_r3_esc_temp_file_limit, sift_r3_esc_tmfd_set_xmax,
    sift_r3_esc_xact_wait_try, sift_xact_touch,
};
use crate::r3_tbl2_ffi::{
    LOCK_WAIT_BLOCK, LOCK_WAIT_SKIP, TM_BEING_MODIFIED, TM_OK, XACT_EVENT_PREPARE, tbl_pg_val,
    tbl_pg_void,
};

fn take_page(
    dbid: u32,
    relid: u32,
    blkno: u32,
    mode: c_int,
    wait_policy: c_int,
    waited: &mut bool,
) -> Result<c_int, sift_host::SiftError> {
    let mut acq = false;
    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
    host_try(|eb| unsafe {
        sift_r3_esc_page_lock_try(dbid, relid, blkno, mode, true, &mut acq, eb)
    })?;
    if acq {
        return Ok(TM_OK);
    }
    if wait_policy != LOCK_WAIT_BLOCK {
        return Ok(TM_BEING_MODIFIED);
    }
    // SAFETY: blocking `LockAcquire` inside `SIFT_HOST_TRY`.
    host_try(|eb| unsafe {
        sift_r3_esc_page_lock_try(dbid, relid, blkno, mode, false, &mut acq, eb)
    })?;
    *waited = true;
    Ok(TM_OK)
}

fn take_modes(
    l: &LocalLock,
    modes: CSiftEscModes,
    wait_policy: c_int,
    waited: &mut bool,
) -> Result<c_int, sift_host::SiftError> {
    let kblk = key_block_of(l.part_id);
    let rblk = block_of(l.part_id);
    let mut r = TM_OK;
    let mut key_taken = false;
    if modes.key != NO_LOCK {
        r = take_page(l.dbid, l.relid, kblk, modes.key, wait_policy, waited)?;
        key_taken = r == TM_OK;
    }
    if r == TM_OK && modes.row != NO_LOCK {
        r = take_page(l.dbid, l.relid, rblk, modes.row, wait_policy, waited)?;
        if r != TM_OK && key_taken {
            // SAFETY: releases just-taken key lock on row-lock failure.
            unsafe { sift_r3_esc_page_unlock(l.dbid, l.relid, kblk, modes.key) };
        }
    }
    Ok(r)
}

fn take_coarse(
    idx: usize,
    mode: c_int,
    wait_policy: c_int,
    waited: &mut bool,
) -> Result<c_int, sift_host::SiftError> {
    let want = coarse_modes(mode);
    let (l_snap, shm, counted) = ESC.with(|cell| {
        let mut st = cell.borrow_mut();
        let shm = st.shm;
        let counted = st.locks[idx].coarse_counted || shm.is_null();
        if !counted {
            st.locks[idx].coarse_counted = true;
        }
        (st.locks[idx], shm, counted)
    });
    if !counted {
        // SAFETY: increments `coarse_active` in shm.
        unsafe { sift_esc_coarse_enter(shm, &l_snap.loc, l_snap.part_id) };
    }
    struct CoarseGuard {
        active: bool,
        idx: usize,
        shm: *mut c_void,
        loc: RelFileLocator,
        part_id: u64,
    }
    impl Drop for CoarseGuard {
        fn drop(&mut self) {
            if self.active {
                ESC.with(|c| {
                    let mut st = c.borrow_mut();
                    if self.idx < st.locks.len() {
                        st.locks[self.idx].coarse_counted = false;
                    }
                });
                if !self.shm.is_null() {
                    // SAFETY: decrements `coarse_active` on failure/unwind.
                    unsafe { sift_esc_coarse_leave(self.shm, &self.loc, self.part_id) };
                }
            }
        }
    }
    let mut guard = CoarseGuard {
        active: !counted,
        idx,
        shm,
        loc: l_snap.loc,
        part_id: l_snap.part_id,
    };

    let mut r = TM_OK;
    while !shm.is_null() && r == TM_OK {
        // SAFETY: probes fast-intent slots for conflicting holder.
        let holder = unsafe { sift_fast_intent_conflict(shm, &l_snap.loc, l_snap.part_id, want) };
        if holder == 0 {
            break;
        }
        // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_host_check_interrupts(eb) })?;
        if wait_policy != LOCK_WAIT_BLOCK {
            r = TM_BEING_MODIFIED;
        } else {
            // SAFETY: waits for `holder` via `XactLockTableWait` inside `SIFT_HOST_TRY`.
            host_try(|eb| unsafe { sift_r3_esc_xact_wait_try(holder, eb) })?;
            *waited = true;
        }
    }
    if r == TM_OK {
        r = take_modes(&l_snap, want, wait_policy, waited)?;
    }
    if r == TM_OK {
        guard.active = false;
    }
    Ok(r)
}

fn take_intent(
    idx: usize,
    mode: c_int,
    wait_policy: c_int,
    reread: &mut bool,
    tmfd: *mut c_void,
) -> Result<c_int, sift_host::SiftError> {
    let want = intent_modes(mode);
    let (already, l_snap, shm, fast_ok, epoch) = ESC.with(|cell| {
        let st = cell.borrow();
        let l = st.locks[idx];
        let ri = st.lock_idx[&(l.loc, SIFT_ESC_PART_ALL)];
        let rl = st.locks[ri];
        (
            c_int::from(l.intent_mode) >= mode,
            l,
            st.shm,
            !st.shm.is_null() && rl.prepared_probe != 2,
            rl.probe_epoch,
        )
    });
    if already {
        return Ok(TM_OK);
    }
    if fast_ok {
        // SAFETY: records fast intention in per-proc shm slot.
        let slot = unsafe {
            sift_fast_intent_set(
                shm,
                &l_snap.loc,
                l_snap.part_id,
                c_int::from(l_snap.fast_slot),
                mode,
                epoch,
            )
        };
        if slot >= 0 {
            ESC.with(|cell| {
                let mut st = cell.borrow_mut();
                note_transition(&mut st, idx);
                let l = &mut st.locks[idx];
                l.fast_slot = slot as i8;
                l.fast_mode = mode as i8;
                l.intent_mode = l.intent_mode.max(mode as i8);
            });
            return Ok(TM_OK);
        }
    }
    let r = take_modes(&l_snap, want, wait_policy, reread)?;
    if r != TM_OK {
        let xmax = conflicting_xid(&l_snap.loc, l_snap.part_id, want);
        // SAFETY: updates `tmfd->xmax`.
        unsafe { sift_r3_esc_tmfd_set_xmax(tmfd, xmax) };
        return Ok(r);
    }
    ESC.with(|cell| {
        let mut st = cell.borrow_mut();
        note_transition(&mut st, idx);
        st.locks[idx].intent_mode = st.locks[idx].intent_mode.max(mode as i8);
    });
    Ok(TM_OK)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn esc_before_row_lock_impl(
    rel: *mut c_void,
    part_id: u64,
    mode: c_int,
    wait_policy: c_int,
    covered_out: *mut bool,
    reread_out: *mut bool,
    tmfd: *mut c_void,
) -> Result<c_int, sift_host::SiftError> {
    {
        sift_xact_touch();
        let mut loc = RelFileLocator::default();
        let mut dbid = 0u32;
        let mut relid = 0u32;
        // SAFETY: reads `Relation` locator and lockRelId.
        unsafe { sift_r3_esc_rel_ids(rel, &mut loc, &mut dbid, &mut relid) };
        let (ri, pi, covered, any_esc) = ESC.with(|cell| {
            let mut st = cell.borrow_mut();
            let ri = ensure_lock(&mut st, loc, dbid, relid, SIFT_ESC_PART_ALL);
            let pi = ensure_lock(&mut st, loc, dbid, relid, part_id);
            let cov = c_int::from(st.locks[ri].esc_mode) >= mode
                || c_int::from(st.locks[pi].esc_mode) >= mode;
            let any = st.locks[ri].esc_mode >= 0 || st.locks[pi].esc_mode >= 0;
            (ri, pi, cov, any)
        });
        let mut reread = false;
        let res = if covered || attach_shm_impl(true).is_null() || any_esc {
            TM_OK
        } else {
            let r = take_intent(ri, mode, wait_policy, &mut reread, tmfd)?;
            if r == TM_OK {
                take_intent(pi, mode, wait_policy, &mut reread, tmfd)?
            } else {
                r
            }
        };
        // SAFETY: caller provides writable output pointers.
        unsafe {
            *covered_out = covered;
            *reread_out = reread;
        }
        Ok(res)
    }
}

/// Direct C-ABI entrypoint `sift_esc_before_row_lock`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_esc_before_row_lock(
    rel: *mut c_void,
    part_id: u64,
    mode: c_int,
    wait_policy: c_int,
    covered_out: *mut bool,
    reread_out: *mut bool,
    tmfd: *mut c_void,
) -> c_int {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            esc_before_row_lock_impl(
                rel,
                part_id,
                mode,
                wait_policy,
                covered_out,
                reread_out,
                tmfd,
            )
        })
    }
}

fn rel_row_cap() -> u32 {
    let bytes = sift_cache_limit_bytes() as u64;
    let rows = bytes / 24 / (SIFT_TOUCHED_ROW_BYTES + 16);
    // SAFETY: reads `sift_limit(rowlock_rel_rows, ...)`.
    let lim = unsafe {
        sift_host_limit_get(
            c"rowlock_rel_rows".as_ptr(),
            i64::from(SIFT_ROWLOCK_REL_ROW_CAP),
        )
    } as u64;
    lim.min((rows / SIFT_TOUCHED_CHUNK_ROWS).max(1) * SIFT_TOUCHED_CHUNK_ROWS) as u32
}

const SIFT_ROWLOCK_ESCALATE_AT: u32 = 32768;
const SIFT_ROWLOCK_SPILL_CAP: u32 = 524_288;
const LOCK_TUPLE_EXCLUSIVE: c_int = 3;

fn esc_eff_caps_local(base_rel_cap: u32, mode: c_int) -> (u32, u32) {
    // SAFETY: reads `sift_limit(rowlock_escalate_at, ...)` via host_pg.
    let lim = unsafe {
        sift_host_limit_get(
            c"rowlock_escalate_at".as_ptr(),
            i64::from(SIFT_ROWLOCK_ESCALATE_AT),
        )
    } as u32;
    // SAFETY: reads `sift_backend_cache_kb` and `temp_file_limit`.
    let (cache_kb, temp_lim) = unsafe {
        (
            sift_r3_esc_backend_cache_kb(),
            sift_r3_esc_temp_file_limit(),
        )
    };
    if lim < SIFT_ROWLOCK_ESCALATE_AT || cache_kb < 4096 || temp_lim >= 0 {
        (lim, base_rel_cap)
    } else if mode >= LOCK_TUPLE_EXCLUSIVE {
        (
            SIFT_ROWLOCK_ESCALATE_AT,
            base_rel_cap.max(SIFT_ROWLOCK_ESCALATE_AT),
        )
    } else {
        (SIFT_ROWLOCK_SPILL_CAP, SIFT_ROWLOCK_SPILL_CAP)
    }
}

fn esc_allow_rel_whole_local(nparts: u32, stripe_full: bool, pglm: bool) -> bool {
    if stripe_full || pglm {
        return true;
    }
    // SAFETY: reads `sift_limit(rowlock_escalate_at, ...)` via host_pg.
    let lim = unsafe {
        sift_host_limit_get(
            c"rowlock_escalate_at".as_ptr(),
            i64::from(SIFT_ROWLOCK_ESCALATE_AT),
        )
    } as u32;
    lim < SIFT_ROWLOCK_ESCALATE_AT && nparts <= 1
}

/// Checks whether a row lock request should escalate to tier 2/3.
///
/// # Safety
/// `loc` must be a valid `RelFileLocator *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_esc_should_escalate(
    loc: *const RelFileLocator,
    part_id: u64,
    mode: c_int,
    stripe_full: bool,
) -> bool {
    // SAFETY: `loc` is valid.
    let locator = unsafe { *loc };
    let (pglm, rl, pl) = ESC.with(|cell| {
        let st = cell.borrow();
        let ri = st.lock_idx.get(&(locator, SIFT_ESC_PART_ALL)).copied();
        let pi = st.lock_idx.get(&(locator, part_id)).copied();
        (st.pglm, ri.map(|i| st.locks[i]), pi.map(|i| st.locks[i]))
    });
    if pglm || stripe_full {
        return true;
    }
    let (Some(rl), Some(pl)) = (rl, pl) else {
        return false;
    };
    if (rl.esc_mode >= 0 && mode > c_int::from(rl.esc_mode))
        || (pl.esc_mode >= 0 && mode > c_int::from(pl.esc_mode))
    {
        return true;
    }
    let (part_cap, rel_cap) = esc_eff_caps_local(rel_row_cap(), mode);
    (pl.tier1_rows >= part_cap && pl.tier1_rows >= pl.retry_at)
        || (rl.tier1_rows >= rel_cap && rl.tier1_rows >= rl.retry_at)
}

fn pin_splits(
    ri: usize,
    wait_policy: c_int,
    waited: &mut bool,
) -> Result<c_int, sift_host::SiftError> {
    let (pinned, dbid, relid) = ESC.with(|c| {
        let st = c.borrow();
        let l = st.locks[ri];
        (l.split_pinned, l.dbid, l.relid)
    });
    if pinned {
        return Ok(TM_OK);
    }
    let r = take_page(
        dbid,
        relid,
        SIFT_F2_SPLIT_LOCK_BLKNO,
        SHARE_LOCK,
        wait_policy,
        waited,
    )?;
    if r == TM_OK {
        // SAFETY: reads current subxid.
        let sub = unsafe { GetCurrentSubTransactionId() };
        ESC.with(|c| {
            let mut st = c.borrow_mut();
            note_transition(&mut st, ri);
            let l = st.locks[ri];
            if let Some(rec) = st
                .sublog
                .iter_mut()
                .rev()
                .take_while(|x| x.subxid == sub)
                .find(|x| x.loc == l.loc && x.part_id == l.part_id)
            {
                rec.took_split_pin = true;
            }
            st.locks[ri].split_pinned = true;
        });
    }
    Ok(r)
}

fn publish_lock(idx: usize) {
    let (shm, l) = ESC.with(|c| {
        let st = c.borrow();
        (st.shm, st.locks[idx])
    });
    if shm.is_null() {
        ESC.with(|c| c.borrow_mut().locks[idx].published = false);
        return;
    }
    let mut a = dir_arg_of(&l);
    // SAFETY: reads current xid.
    a.cur = unsafe { GetCurrentTransactionId() };
    let pub_ok = dir_apply(DirOp::Publish, &a);
    ESC.with(|c| c.borrow_mut().locks[idx].published = pub_ok);
    if !pub_ok {
        // SAFETY: logs overflow and increments counter.
        unsafe {
            let si = sift_esc_stripe_of(&l.loc, l.part_id);
            let cap = sift_esc_dir_cap(shm);
            sift_r3_esc_dir_overflow_inc_and_log(shm, si, cap);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn esc_promote_impl(
    rel: *mut c_void,
    part_id: u64,
    nparts: u32,
    mode: c_int,
    wait_policy: c_int,
    stripe_full: bool,
    release_cb: unsafe extern "C" fn(*const RelFileLocator, u64, u32),
    escalated_out: *mut bool,
    reread_out: *mut bool,
    tmfd: *mut c_void,
) -> Result<c_int, sift_host::SiftError> {
    {
        let mut loc = RelFileLocator::default();
        let mut dbid = 0u32;
        let mut relid = 0u32;
        // SAFETY: reads `Relation` locator and lockRelId.
        unsafe { sift_r3_esc_rel_ids(rel, &mut loc, &mut dbid, &mut relid) };
        // SAFETY: reads limit.
        let part_rel_lim = unsafe {
            sift_host_limit_get(
                c"rowlock_part_rel".as_ptr(),
                i64::from(SIFT_ROWLOCK_PART_TO_REL_AT),
            )
        } as u32;
        let (ri, pi, whole, t_idx, esc_mode, must, split_pinned) = ESC.with(|cell| {
            let mut st = cell.borrow_mut();
            let ri = ensure_lock(&mut st, loc, dbid, relid, SIFT_ESC_PART_ALL);
            let pi = ensure_lock(&mut st, loc, dbid, relid, part_id);
            let whole = st.locks[ri].esc_mode >= 0
                || st.locks[ri].n_esc_parts >= part_rel_lim
                || esc_allow_rel_whole_local(nparts, stripe_full, st.pglm);
            let t_idx = if whole { ri } else { pi };
            let t = st.locks[t_idx];
            let em = mode
                .max(c_int::from(t.held_max))
                .max(c_int::from(t.esc_mode));
            let must =
                stripe_full || st.pglm || (t.esc_mode >= 0 && mode > c_int::from(t.esc_mode));
            (ri, pi, whole, t_idx, em, must, st.locks[ri].split_pinned)
        });
        let mut reread = false;
        let mut r = TM_OK;
        if !whole && !split_pinned {
            r = pin_splits(ri, wait_policy, &mut reread)?;
            reread = r == TM_OK;
            if r == TM_OK {
                // SAFETY: caller provides writable outputs.
                unsafe {
                    *escalated_out = false;
                    *reread_out = true;
                }
                return Ok(TM_OK);
            }
        }
        if r == TM_OK {
            r = take_coarse(t_idx, esc_mode, wait_policy, &mut reread)?;
        }
        if r != TM_OK && !must {
            ESC.with(|c| {
                let mut st = c.borrow_mut();
                st.locks[pi].retry_at = st.locks[pi].tier1_rows + SIFT_ROWLOCK_RETRY_ROWS;
                st.locks[ri].retry_at = st.locks[ri].tier1_rows + SIFT_ROWLOCK_RETRY_ROWS;
            });
            // SAFETY: caller provides writable outputs.
            unsafe {
                *escalated_out = false;
                *reread_out = reread;
            }
            return Ok(TM_OK);
        }
        if r != TM_OK {
            let t_snap = ESC.with(|c| c.borrow().locks[t_idx]);
            let xmax = conflicting_xid(&t_snap.loc, t_snap.part_id, coarse_modes(esc_mode));
            // SAFETY: writes `tmfd->xmax`.
            unsafe { sift_r3_esc_tmfd_set_xmax(tmfd, xmax) };
            // SAFETY: caller provides writable outputs.
            unsafe {
                *escalated_out = false;
                *reread_out = reread;
            }
            return Ok(r);
        }
        // SAFETY: reads current subxid.
        let sub = unsafe { GetCurrentSubTransactionId() };
        let (t_loc, t_pid, absorb_args) = ESC.with(|cell| {
            let mut st = cell.borrow_mut();
            note_transition(&mut st, t_idx);
            if !whole && st.locks[t_idx].esc_mode < 0 {
                st.locks[ri].n_esc_parts += 1;
            }
            st.locks[t_idx].esc_mode = esc_mode as i8;
            st.locks[t_idx].esc_sub = sub;
            let mut abs = Vec::new();
            if whole {
                for l in &mut st.locks {
                    if l.loc == loc
                        && l.part_id != SIFT_ESC_PART_ALL
                        && l.published
                        && l.esc_sub == sub
                    {
                        abs.push(dir_arg_of(l));
                        l.published = false;
                    }
                }
            }
            (st.locks[t_idx].loc, st.locks[t_idx].part_id, abs)
        });
        publish_lock(t_idx);
        for a in absorb_args {
            let _ = dir_apply(DirOp::Remove, &a);
        }
        // SAFETY: runs release callback inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_esc_release_cb_try(release_cb, &t_loc, t_pid, sub, eb) })?;
        // SAFETY: caller provides writable outputs.
        unsafe {
            *escalated_out = true;
            *reread_out = true;
        }
        Ok(TM_OK)
    }
}

/// Direct C-ABI entrypoint `sift_esc_promote`.
///
/// # Safety
/// All pointers and callback must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_esc_promote(
    rel: *mut c_void,
    part_id: u64,
    nparts: u32,
    mode: c_int,
    wait_policy: c_int,
    stripe_full: bool,
    release_cb: unsafe extern "C" fn(*const RelFileLocator, u64, u32),
    escalated_out: *mut bool,
    reread_out: *mut bool,
    tmfd: *mut c_void,
) -> c_int {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            esc_promote_impl(
                rel,
                part_id,
                nparts,
                mode,
                wait_policy,
                stripe_full,
                release_cb,
                escalated_out,
                reread_out,
                tmfd,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_esc_pre_prepare`.
///
/// # Safety
/// `release_cb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_esc_pre_prepare(
    release_cb: unsafe extern "C" fn(*const RelFileLocator, u64, u32),
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(core::ptr::null_mut(), || esc_pre_prepare_impl(release_cb));
    }
}

fn esc_pre_prepare_impl(
    release_cb: unsafe extern "C" fn(*const RelFileLocator, u64, u32),
) -> Result<(), sift_host::SiftError> {
    {
        // SAFETY: reads `max_locks_per_xact`.
        let mut budget = unsafe { sift_r3_esc_max_locks_per_xact() }.max(0) as u32;
        let nlocks = ESC.with(|c| c.borrow().locks.len());
        let shm = ESC.with(|c| c.borrow().shm);

        for i in 0..nlocks {
            let info = ESC.with(|c| {
                let st = c.borrow();
                let l = st.locks[i];
                let ri = st.lock_idx.get(&(l.loc, SIFT_ESC_PART_ALL)).copied();
                (l, ri, ri.map(|r| st.locks[r].esc_mode))
            });
            let (l, Some(ri), Some(rel_esc)) = info else {
                continue;
            };
            if l.part_id == SIFT_ESC_PART_ALL
                || l.tier1_rows == 0
                || l.esc_mode >= 0
                || rel_esc >= 0
                || shm.is_null()
            {
                continue;
            }
            if l.tier1_rows <= budget {
                budget -= l.tier1_rows;
                continue;
            }
            let mut waited = false;
            if pin_splits(ri, LOCK_WAIT_SKIP, &mut waited)? == TM_OK {
                let mode = c_int::from(l.held_max);
                if take_coarse(i, mode, LOCK_WAIT_SKIP, &mut waited)? == TM_OK {
                    // SAFETY: reads current subxid.
                    let sub = unsafe { GetCurrentSubTransactionId() };
                    ESC.with(|c| {
                        let mut st = c.borrow_mut();
                        st.locks[i].esc_mode = mode as i8;
                        st.locks[i].esc_sub = sub;
                        st.locks[ri].n_esc_parts += 1;
                    });
                    publish_lock(i);
                    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
                    host_try(|eb| unsafe {
                        sift_r3_esc_release_cb_try(release_cb, &l.loc, l.part_id, sub, eb)
                    })?;
                }
            }
        }

        for i in 0..nlocks {
            let l = ESC.with(|c| c.borrow().locks[i]);
            if l.published {
                let a = dir_arg_of(&l);
                let _ = dir_apply(DirOp::Prepared, &a);
            }
            let mut waited = false;
            if l.fast_mode >= 0 {
                let _ = take_modes(
                    &l,
                    intent_modes(c_int::from(l.fast_mode)),
                    LOCK_WAIT_SKIP,
                    &mut waited,
                )?;
                // SAFETY: releases fast-intent slot.
                unsafe { sift_fast_intent_restore(shm, c_int::from(l.fast_slot), -1) };
                ESC.with(|c| {
                    let mut st = c.borrow_mut();
                    st.locks[i].fast_mode = -1;
                    st.locks[i].fast_slot = -1;
                });
            }
            let is_rel_esc =
                l.part_id == SIFT_ESC_PART_ALL && (l.esc_mode >= 0 || l.n_esc_parts > 0);
            if is_rel_esc && !l.prepared_marked {
                let mut acq = false;
                // SAFETY: acquires 2PC marker page lock inside `SIFT_HOST_TRY`.
                host_try(|eb| unsafe {
                    sift_r3_esc_page_lock_try(
                        l.dbid,
                        l.relid,
                        SIFT_F2_ROW_2PC_LOCK_BLKNO,
                        ROW_SHARE_LOCK,
                        false,
                        &mut acq,
                        eb,
                    )
                })?;
                ESC.with(|c| c.borrow_mut().locks[i].prepared_marked = true);
            }
        }
        Ok(())
    }
}

/// Bumps `prepared_epoch` after PREPARE markers are installed.
#[unsafe(no_mangle)]
pub extern "C" fn sift_esc_prepared() {
    ESC.with(|c| {
        let st = c.borrow();
        if !st.shm.is_null() && !st.locks.is_empty() {
            // SAFETY: atomic fetch_add on `prepared_epoch`.
            unsafe { sift_r3_esc_prepared_epoch_inc(st.shm) };
        }
    });
}

/// Cleans up escalation locks and per-transaction state at transaction end.
#[unsafe(no_mangle)]
pub extern "C" fn sift_esc_xact_end(event: c_int) {
    let (shm, locks) = ESC.with(|c| {
        let mut st = c.borrow_mut();
        let shm = st.shm;
        let locks = core::mem::take(&mut st.locks);
        let _ = core::mem::take(&mut st.lock_idx);
        let _ = core::mem::take(&mut st.sublog);
        st.pglm = false;
        (shm, locks)
    });
    if !shm.is_null() {
        for l in &locks {
            if l.coarse_counted {
                // SAFETY: decrements `coarse_active`.
                unsafe { sift_esc_coarse_leave(shm, &l.loc, l.part_id) };
            }
        }
        // SAFETY: clears all per-proc fast intentions.
        unsafe { sift_fast_intent_release_all(shm) };
    }
    if event != XACT_EVENT_PREPARE {
        for l in &locks {
            if l.published {
                let a = dir_arg_of(l);
                let _ = dir_apply(DirOp::Remove, &a);
            }
        }
    }
    // SAFETY: deletes transaction memory context if created.
    unsafe { sift_r3_esc_reset_txn_cx() };
}
