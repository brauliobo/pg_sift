//! Format 1 trigger drop & orphan-cleanup orchestration (`src/col/f1/track/drop.c` cutover).

use core::cell::UnsafeCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use std::collections::HashSet;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::r3_f1_bm_ffi::track::{
    INVALID_OID, INVALID_XID, TrackTriggerC, oid_is_valid, sift_r3_trk_now_us,
    sift_r3_trk_recovery_in_progress, xid_is_valid,
};

const ORPHAN_RETRY_MAX_US: i64 = 30 * 1_000_000;
const ORPHAN_NAP_START_MS: i32 = 25;
const ORPHAN_NAP_CAP_MS: i32 = 250;
const XACT_EVENT_ABORT: c_int = 2;

struct DropState {
    loaded_stmt: i64,
    concurrent_index: u32,
    concurrent_heap: u32,
}

impl DropState {
    const fn new() -> Self {
        Self {
            loaded_stmt: 0,
            concurrent_index: INVALID_OID,
            concurrent_heap: INVALID_OID,
        }
    }
}

struct SyncDrop(UnsafeCell<DropState>);
// SAFETY: Postgres backend is single-threaded.
unsafe impl Sync for SyncDrop {}

static DROP_ST: SyncDrop = SyncDrop(UnsafeCell::new(DropState::new()));

unsafe extern "C" {
    fn sift_r3_drop_delete_trigger(trigger: u32, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_drop_on_dropping(
        indexoid: u32,
        heapoid: u32,
        concurrent: bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_drop_ask_orphans(xid: u32, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_drop_track_func(
        missing_ok: bool,
        out_oid: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_drop_list_orphans(
        funcoid: u32,
        heapoid_filter: u32,
        out_arr: *mut *mut TrackTriggerC,
        out_n: *mut c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_drop_clean_heap_orphans(
        heapoid: u32,
        funcoid: u32,
        oids: *const u32,
        n: c_int,
        out_clean: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_drop_cond_lock_delete(
        relid: u32,
        trig_oid: u32,
        funcoid: u32,
        out_locked: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_catalog_write_ok() -> bool;
    fn sift_r3_drop_cci(eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_drop_top_xid(out_xid: *mut u32, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_drop_top_xid_if_any() -> u32;
    fn sift_r3_drop_stmt_start_ts() -> i64;
    fn sift_r3_drop_xact_is_pre_end(event: c_int) -> bool;
    fn sift_r3_drop_rel_exists(oid: u32, out_exists: *mut bool, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_drop_finish_concurrent(heapoid: u32, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_drop_finish_keystore(out_deleted: *mut bool, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_drop_test_gate_and_mutant(out_skip: *mut bool, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_drop_init_callbacks(
        out_in_xact: *mut bool,
        out_stmt_ts: *mut i64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_drop_worker_enter(
        xid: u32,
        out_run: *mut bool,
        out_funcoid: *mut u32,
        out_slot: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_drop_worker_take_work(
        slot: *mut c_void,
        first: bool,
        last_seq: *mut u64,
        seen_seq: *mut u64,
        out_xids: *mut u32,
        max_xids: c_int,
        out_nxids: *mut c_int,
        out_new_work: *mut bool,
    );
    fn sift_r3_drop_worker_wait_xids(
        xids: *const u32,
        nxids: c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_drop_worker_list_orphans_tx(
        funcoid: u32,
        out_arr: *mut *mut TrackTriggerC,
        out_n: *mut c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_drop_worker_drop_one(
        trig_oid: u32,
        relid: u32,
        funcoid: u32,
        out_done: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_drop_worker_check_done(
        slot: *mut c_void,
        seen_seq: u64,
        all: bool,
        expired: bool,
        out_done: *mut bool,
        out_rerun: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_drop_worker_nap(nap_ms: c_int, eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_drop_worker_leave(eb: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_drop_convert_impl(out_n: *mut c_int, eb: *mut SiftErrBuf) -> SiftStatus;
}

pub fn clean_orphans_impl(heapoid: u32) -> Result<bool, SiftError> {
    // SAFETY: recovery check.
    if unsafe { sift_r3_trk_recovery_in_progress() } {
        return Ok(true);
    }
    let mut funcoid = INVALID_OID;
    crate::guard::host_try(|eb| {
        // SAFETY: looks up track_changes trigger function OID.
        unsafe { sift_r3_drop_track_func(true, &mut funcoid, eb) }
    })?;
    if !oid_is_valid(funcoid) {
        return Ok(true);
    }
    let mut arr: *mut TrackTriggerC = ptr::null_mut();
    let mut n: c_int = 0;
    crate::guard::host_try(|eb2| {
        // SAFETY: lists orphaned triggers for `heapoid`.
        unsafe { sift_r3_drop_list_orphans(funcoid, heapoid, &mut arr, &mut n, eb2) }
    })?;
    if n <= 0 || arr.is_null() {
        // SAFETY: safe to free null or empty array.
        unsafe { crate::c_host::sift_host_free(arr.cast()) };
        return Ok(true);
    }
    // SAFETY: `arr` has `n` valid `TrackTriggerC` elements.
    let oids: Vec<u32> = unsafe { core::slice::from_raw_parts(arr, n as usize) }
        .iter()
        .map(|t| t.oid)
        .collect();
    // SAFETY: frees list returned by `sift_r3_drop_list_orphans`.
    unsafe { crate::c_host::sift_host_free(arr.cast()) };

    let mut clean = false;
    crate::guard::host_try(|eb3| {
        // SAFETY: attempts conditional lock + orphan trigger drop.
        unsafe {
            sift_r3_drop_clean_heap_orphans(
                heapoid,
                funcoid,
                oids.as_ptr(),
                oids.len() as c_int,
                &mut clean,
                eb3,
            )
        }
    })?;
    if !clean {
        crate::guard::host_try(|eb4| {
            // SAFETY: asks orphan worker when lock is busy.
            unsafe { sift_r3_drop_ask_orphans(INVALID_XID, eb4) }
        })?;
    }
    Ok(clean)
}

unsafe fn take_triggers(arr: *mut TrackTriggerC, n: c_int) -> Vec<TrackTriggerC> {
    // SAFETY: `arr` holds `n` valid entries when non-null and `n > 0`.
    let out = unsafe { crate::guard::opt_slice(arr, n.max(0) as usize) }.to_vec();
    // SAFETY: frees host-allocated trigger list.
    unsafe { crate::c_host::sift_host_free(arr.cast()) };
    out
}

fn remove_orphans_impl(funcoid: u32) -> Result<(), SiftError> {
    let mut arr: *mut TrackTriggerC = ptr::null_mut();
    let mut n: c_int = 0;
    crate::guard::host_try(|eb| {
        // SAFETY: lists all orphaned triggers in database.
        unsafe { sift_r3_drop_list_orphans(funcoid, INVALID_OID, &mut arr, &mut n, eb) }
    })?;
    // SAFETY: `arr` has `n` valid entries allocated by `sift_r3_drop_list_orphans`.
    let list = unsafe { take_triggers(arr, n) };

    // SAFETY: read-only catalog write check.
    if !unsafe { sift_catalog_write_ok() } {
        if !list.is_empty() {
            let mut xid = INVALID_XID;
            // SAFETY: gets top transaction id.
            crate::guard::host_try(|eb2| unsafe { sift_r3_drop_top_xid(&mut xid, eb2) })?;
            // SAFETY: asks orphan worker to wait on `xid`.
            crate::guard::host_try(|eb3| unsafe { sift_r3_drop_ask_orphans(xid, eb3) })?;
        }
        return Ok(());
    }
    let mut later = false;
    for t in &list {
        let mut locked = false;
        crate::guard::host_try(|eb2| {
            // SAFETY: conditionally locks table and deletes trigger if still orphan.
            unsafe { sift_r3_drop_cond_lock_delete(t.relid, t.oid, funcoid, &mut locked, eb2) }
        })?;
        if !locked {
            later = true;
        }
    }
    // SAFETY: CommandCounterIncrement.
    crate::guard::host_try(|eb_cci| unsafe { sift_r3_drop_cci(eb_cci) })?;
    if later {
        let mut xid = INVALID_XID;
        // SAFETY: gets top transaction id.
        crate::guard::host_try(|eb2| unsafe { sift_r3_drop_top_xid(&mut xid, eb2) })?;
        // SAFETY: asks orphan worker.
        crate::guard::host_try(|eb3| unsafe { sift_r3_drop_ask_orphans(xid, eb3) })?;
    }
    Ok(())
}

/// # Safety
/// Caller must uphold the FFI and backend state invariants for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_concurrent_valid() -> bool {
    // SAFETY: single-threaded backend state.
    let st = unsafe { &*DROP_ST.0.get() };
    oid_is_valid(st.concurrent_index)
}

/// # Safety
/// `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_delete_trigger(
    trigger: u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: deletes trigger object via PG hook.
        crate::guard::host_try(|heb| unsafe { sift_r3_drop_delete_trigger(trigger, heb) })
    })
}

/// # Safety
/// `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_dropping(
    indexoid: u32,
    heapoid: u32,
    concurrent: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        crate::guard::host_try(|heb| {
            // SAFETY: updates stats, arena, keystore/xact hook.
            unsafe { sift_r3_drop_on_dropping(indexoid, heapoid, concurrent, heb) }
        })?;
        if concurrent {
            // SAFETY: single-threaded backend state.
            let st = unsafe { &mut *DROP_ST.0.get() };
            st.concurrent_index = indexoid;
            st.concurrent_heap = heapoid;
        }
        Ok(())
    })
}

/// # Safety
/// `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_orphan_fired(eb: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: recovery check.
        if unsafe { sift_r3_trk_recovery_in_progress() } {
            return Ok(());
        }
        // SAFETY: asks orphan worker.
        crate::guard::host_try(|heb| unsafe { sift_r3_drop_ask_orphans(INVALID_XID, heb) })
    })
}

/// # Safety
/// `out_clean`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_clean_orphans(
    heapoid: u32,
    out_clean: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let clean = clean_orphans_impl(heapoid)?;
        // SAFETY: `out_clean` is non-null.
        unsafe { *out_clean = clean };
        Ok(())
    })
}

/// # Safety
/// `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_gone_xact(
    event: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: single-threaded backend state.
        let st = unsafe { &mut *DROP_ST.0.get() };
        if event == XACT_EVENT_ABORT {
            st.concurrent_index = INVALID_OID;
            st.concurrent_heap = INVALID_OID;
        }
        // SAFETY: reads current statement start timestamp.
        if st.loaded_stmt != 0 && unsafe { sift_r3_drop_stmt_start_ts() } != st.loaded_stmt {
            st.loaded_stmt = 0;
        }
        // SAFETY: pure xact/recovery check.
        if unsafe { !sift_r3_drop_xact_is_pre_end(event) || sift_r3_trk_recovery_in_progress() } {
            return Ok(());
        }
        if oid_is_valid(st.concurrent_index) {
            let mut exists = false;
            crate::guard::host_try(|heb| {
                // SAFETY: checks RELOID syscache.
                unsafe { sift_r3_drop_rel_exists(st.concurrent_index, &mut exists, heb) }
            })?;
            if !exists {
                crate::guard::host_try(|heb2| {
                    // SAFETY: touches xact and notes keystore drop for `concurrent_heap`.
                    unsafe { sift_r3_drop_finish_concurrent(st.concurrent_heap, heb2) }
                })?;
                st.concurrent_index = INVALID_OID;
                st.concurrent_heap = INVALID_OID;
            }
        }
        let mut deleted = false;
        crate::guard::host_try(|heb| {
            // SAFETY: finishes pending keystore drops.
            unsafe { sift_r3_drop_finish_keystore(&mut deleted, heb) }
        })?;
        // SAFETY: reads top xid if any.
        let loading = st.loaded_stmt != 0 && xid_is_valid(unsafe { sift_r3_drop_top_xid_if_any() });
        let mut funcoid = INVALID_OID;
        if deleted || loading {
            crate::guard::host_try(|heb2| {
                // SAFETY: looks up trigger function OID.
                unsafe { sift_r3_drop_track_func(true, &mut funcoid, heb2) }
            })?;
        }
        if (!deleted && !loading) || !oid_is_valid(funcoid) {
            return Ok(());
        }
        if !deleted {
            let mut arr: *mut TrackTriggerC = ptr::null_mut();
            let mut n: c_int = 0;
            crate::guard::host_try(|heb3| {
                // SAFETY: checks if any orphan triggers exist.
                unsafe { sift_r3_drop_list_orphans(funcoid, INVALID_OID, &mut arr, &mut n, heb3) }
            })?;
            // SAFETY: frees list.
            unsafe { crate::c_host::sift_host_free(arr.cast()) };
            if n == 0 {
                return Ok(());
            }
        }
        let mut skip = false;
        crate::guard::host_try(|heb4| {
            // SAFETY: testing drop gate + mutant check.
            unsafe { sift_r3_drop_test_gate_and_mutant(&mut skip, heb4) }
        })?;
        if skip {
            return Ok(());
        }
        remove_orphans_impl(funcoid)?;
        // SAFETY: CommandCounterIncrement.
        crate::guard::host_try(|heb_cci| unsafe { sift_r3_drop_cci(heb_cci) })
    })
}

/// # Safety
/// `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_init(eb: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut in_xact = false;
        let mut stmt_ts = 0i64;
        crate::guard::host_try(|heb| {
            // SAFETY: registers xact callback and reads statement start ts.
            unsafe { sift_r3_drop_init_callbacks(&mut in_xact, &mut stmt_ts, heb) }
        })?;
        if in_xact {
            // SAFETY: single-threaded backend state.
            let st = unsafe { &mut *DROP_ST.0.get() };
            st.loaded_stmt = stmt_ts;
        }
        Ok(())
    })
}

/// # Safety
/// `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_orphans_main(
    xid: u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut run = false;
        let mut funcoid = INVALID_OID;
        let mut slot: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|heb| {
            // SAFETY: acquires worker advisory lock, registers exit handler & shm slot.
            unsafe { sift_r3_drop_worker_enter(xid, &mut run, &mut funcoid, &mut slot, heb) }
        })?;
        if !run {
            return Ok(());
        }

        let res: Result<(), SiftError> = (|| {
            let mut pending = [0u32; 9];
            let mut npending: usize = 0;
            if xid_is_valid(xid) {
                pending[0] = xid;
                npending = 1;
            }
            // SAFETY: reads current timestamp.
            let mut deadline = unsafe { sift_r3_trk_now_us() } + ORPHAN_RETRY_MAX_US;
            let mut nap_ms = ORPHAN_NAP_START_MS;
            let mut first = true;
            let mut last_seq = 0u64;

            loop {
                let mut seen_seq = 0u64;
                if !slot.is_null() {
                    let mut take_n: c_int = 0;
                    let mut new_work = false;
                    // SAFETY: `slot` is valid shared-memory slot from `worker_enter`.
                    unsafe {
                        sift_r3_drop_worker_take_work(
                            slot,
                            first,
                            &mut last_seq,
                            &mut seen_seq,
                            pending.as_mut_ptr().add(npending),
                            (pending.len() - npending) as c_int,
                            &mut take_n,
                            &mut new_work,
                        );
                    }
                    npending += take_n.max(0) as usize;
                    first = false;
                    if new_work {
                        nap_ms = ORPHAN_NAP_START_MS;
                        // SAFETY: reads current timestamp.
                        deadline = unsafe { sift_r3_trk_now_us() } + ORPHAN_RETRY_MAX_US;
                    }
                }
                if npending > 0 {
                    crate::guard::host_try(|eb_w| {
                        // SAFETY: waits for pending xids in a short transaction.
                        unsafe {
                            sift_r3_drop_worker_wait_xids(pending.as_ptr(), npending as c_int, eb_w)
                        }
                    })?;
                    npending = 0;
                    nap_ms = ORPHAN_NAP_START_MS;
                    // SAFETY: reads current timestamp.
                    deadline = unsafe { sift_r3_trk_now_us() } + ORPHAN_RETRY_MAX_US;
                }

                // One pass over orphan triggers.
                let mut arr: *mut TrackTriggerC = ptr::null_mut();
                let mut n: c_int = 0;
                crate::guard::host_try(|eb_l| {
                    // SAFETY: lists orphans in its own transaction.
                    unsafe { sift_r3_drop_worker_list_orphans_tx(funcoid, &mut arr, &mut n, eb_l) }
                })?;
                // SAFETY: `arr` has `n` valid entries allocated by `sift_r3_drop_worker_list_orphans_tx`.
                let orphans = unsafe { take_triggers(arr, n) };

                let mut busy = HashSet::new();
                let mut all = true;
                for t in &orphans {
                    if busy.contains(&t.relid) {
                        continue;
                    }
                    let mut done = false;
                    crate::guard::host_try(|eb_d| {
                        // SAFETY: drops one orphan trigger under lock_timeout.
                        unsafe {
                            sift_r3_drop_worker_drop_one(t.oid, t.relid, funcoid, &mut done, eb_d)
                        }
                    })?;
                    if !done {
                        busy.insert(t.relid);
                        all = false;
                    }
                }

                // SAFETY: reads current timestamp.
                let now = unsafe { sift_r3_trk_now_us() };
                if !slot.is_null() {
                    let mut done = false;
                    let mut rerun = false;
                    crate::guard::host_try(|eb_k| {
                        // SAFETY: checks shm seq under spinlock and clears slot when finished.
                        unsafe {
                            sift_r3_drop_worker_check_done(
                                slot,
                                seen_seq,
                                all,
                                now >= deadline,
                                &mut done,
                                &mut rerun,
                                eb_k,
                            )
                        }
                    })?;
                    if done {
                        break;
                    }
                    if rerun {
                        nap_ms = ORPHAN_NAP_START_MS;
                        deadline = now + ORPHAN_RETRY_MAX_US;
                        continue;
                    }
                } else if all || now >= deadline {
                    break;
                }
                // SAFETY: sleeps on latch for `nap_ms`.
                crate::guard::host_try(|eb_n| unsafe { sift_r3_drop_worker_nap(nap_ms, eb_n) })?;
                nap_ms = (nap_ms * 2).min(ORPHAN_NAP_CAP_MS);
            }
            Ok(())
        })();

        let mut eb_lv = SiftErrBuf::default();
        // SAFETY: releases worker advisory lock.
        let _ = unsafe { sift_r3_drop_worker_leave(&mut eb_lv) };
        res
    })
}

/// # Safety
/// `out_n`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_convert(
    out_n: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut n: c_int = 0;
        // SAFETY: runs superuser check and converts legacy trigger dependencies.
        crate::guard::host_try(|heb| unsafe { sift_r3_drop_convert_impl(&mut n, heb) })?;
        // SAFETY: `out_n` is non-null.
        unsafe { *out_n = n };
        Ok(())
    })
}
