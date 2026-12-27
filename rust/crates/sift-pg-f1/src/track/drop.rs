//! Format 1 trigger drop & orphan-cleanup orchestration (`src/col/f1/track/drop.c` cutover).

use crate::common::host_out;
use core::cell::UnsafeCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::host_result;
use std::collections::HashSet;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::track::{
    INVALID_OID, INVALID_XID, TrackTriggerC, oid_is_valid, sift_r3_trk_now_us,
    sift_r3_trk_recovery_in_progress, xid_is_valid,
};

const ORPHAN_RETRY_MAX_US: i64 = 30 * 1_000_000;
const ORPHAN_NAP_START_MS: i32 = 25;
const ORPHAN_NAP_CAP_MS: i32 = 250;
use crate::abi::consts::XACT_EVENT_ABORT;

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

use crate::pg::externs::sift_catalog_write_ok;

use super::transaction_hooks::{
    sift_r3_drop_ask_orphans, sift_r3_drop_cci, sift_r3_drop_clean_heap_orphans,
    sift_r3_drop_cond_lock_delete, sift_r3_drop_convert_impl, sift_r3_drop_delete_trigger,
    sift_r3_drop_finish_concurrent, sift_r3_drop_finish_keystore, sift_r3_drop_init_callbacks,
    sift_r3_drop_list_orphans, sift_r3_drop_on_dropping, sift_r3_drop_rel_exists,
    sift_r3_drop_stmt_start_ts, sift_r3_drop_test_gate_and_mutant, sift_r3_drop_top_xid,
    sift_r3_drop_top_xid_if_any, sift_r3_drop_track_func, sift_r3_drop_worker_check_done,
    sift_r3_drop_worker_drop_one, sift_r3_drop_worker_enter, sift_r3_drop_worker_leave,
    sift_r3_drop_worker_list_orphans_tx, sift_r3_drop_worker_nap, sift_r3_drop_worker_take_work,
    sift_r3_drop_worker_wait_xids, sift_r3_drop_xact_is_pre_end,
};

pub fn clean_orphans_impl(heapoid: u32) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if sift_r3_trk_recovery_in_progress() {
            return Ok(true);
        }
        let funcoid = host_out(INVALID_OID, |output, eb| {
            sift_r3_drop_track_func(true, output, eb)
        })?;
        if !oid_is_valid(funcoid) {
            return Ok(true);
        }
        let mut arr = ptr::null_mut();
        let n: c_int = host_out(0, |output, err| {
            sift_r3_drop_list_orphans(funcoid, heapoid, &mut arr, output, err)
        })?;
        if n <= 0 || arr.is_null() {
            crate::c_host::sift_host_free(arr);
            return Ok(true);
        }
        let oids: Vec<u32> = core::slice::from_raw_parts(arr, n as usize)
            .iter()
            .map(|t| t.oid)
            .collect();
        crate::c_host::sift_host_free(arr);

        let clean = host_out(false, |output, err| {
            sift_r3_drop_clean_heap_orphans(
                heapoid,
                funcoid,
                oids.as_ptr(),
                oids.len() as c_int,
                output,
                err,
            )
        })?;
        if !clean {
            host_result!(sift_r3_drop_ask_orphans(INVALID_XID))?;
        }
        Ok(clean)
    }
}

unsafe fn take_triggers(arr: *mut TrackTriggerC, n: c_int) -> Vec<TrackTriggerC> {
    // SAFETY: `arr` holds `n` valid entries when non-null and `n > 0`.
    let out = unsafe { crate::guard::opt_slice(arr, n.max(0) as usize) }.to_vec();
    // SAFETY: frees host-allocated trigger list.
    unsafe { crate::c_host::sift_host_free(arr) };
    out
}

fn remove_orphans_impl(funcoid: u32) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut arr = ptr::null_mut();
        let n: c_int = host_out(0, |output, err| {
            sift_r3_drop_list_orphans(funcoid, INVALID_OID, &mut arr, output, err)
        })?;
        let list = take_triggers(arr, n);

        if !sift_catalog_write_ok() {
            if !list.is_empty() {
                let xid = sift_r3_drop_top_xid()?;
                host_result!(sift_r3_drop_ask_orphans(xid))?;
            }
            return Ok(());
        }
        let mut later = false;
        for t in &list {
            let locked = host_out(false, |output, err| {
                sift_r3_drop_cond_lock_delete(t.relid, t.oid, funcoid, output, err)
            })?;
            if !locked {
                later = true;
            }
        }
        host_result!(sift_r3_drop_cci())?;
        if later {
            let xid = sift_r3_drop_top_xid()?;
            host_result!(sift_r3_drop_ask_orphans(xid))?;
        }
        Ok(())
    }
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
/// Caller must uphold the PostgreSQL backend context requirements.
pub unsafe fn sift_rs_col_track_delete_trigger(trigger: u32) -> Result<(), SiftError> {
    // SAFETY: deletes trigger object via PG hook.
    unsafe { host_result!(sift_r3_drop_delete_trigger(trigger)) }
}

/// # Safety
/// Caller must uphold the PostgreSQL backend context requirements.
pub unsafe fn sift_rs_col_track_dropping(
    indexoid: u32,
    heapoid: u32,
    concurrent: bool,
) -> Result<(), SiftError> {
    // SAFETY: updates stats, arena, keystore/xact hook.
    unsafe { host_result!(sift_r3_drop_on_dropping(indexoid, heapoid, concurrent)) }?;
    if concurrent {
        // SAFETY: single-threaded backend state.
        let st = unsafe { &mut *DROP_ST.0.get() };
        st.concurrent_index = indexoid;
        st.concurrent_heap = heapoid;
    }
    Ok(())
}

/// # Safety
/// must be valid per the C-ABI contract.
pub unsafe fn sift_rs_col_track_orphan_fired() -> Result<(), SiftError> {
    if sift_r3_trk_recovery_in_progress() {
        return Ok(());
    }
    // SAFETY: asks orphan worker.
    unsafe { host_result!(sift_r3_drop_ask_orphans(INVALID_XID)) }
}

/// # Safety
/// `out_clean`, `eb` must be valid per the C-ABI contract.
pub unsafe fn sift_rs_col_track_clean_orphans(
    heapoid: u32,
    out_clean: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let clean = clean_orphans_impl(heapoid)?;
    *out_clean = clean;
    Ok(())
}

/// # Safety
/// `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_gone_xact(
    event: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let st = &mut *DROP_ST.0.get();
            if event == XACT_EVENT_ABORT {
                st.concurrent_index = INVALID_OID;
                st.concurrent_heap = INVALID_OID;
            }
            if st.loaded_stmt != 0 && sift_r3_drop_stmt_start_ts() != st.loaded_stmt {
                st.loaded_stmt = 0;
            }
            if !sift_r3_drop_xact_is_pre_end(event) || sift_r3_trk_recovery_in_progress() {
                return Ok(());
            }
            if oid_is_valid(st.concurrent_index) {
                let exists = sift_r3_drop_rel_exists(st.concurrent_index)?;
                if !exists {
                    sift_r3_drop_finish_concurrent(st.concurrent_heap)?;
                    st.concurrent_index = INVALID_OID;
                    st.concurrent_heap = INVALID_OID;
                }
            }
            let deleted = sift_r3_drop_finish_keystore()?;
            let loading = st.loaded_stmt != 0 && xid_is_valid(sift_r3_drop_top_xid_if_any());
            let mut funcoid = INVALID_OID;
            if deleted || loading {
                host_result!(sift_r3_drop_track_func(true, &mut funcoid))?;
            }
            if (!deleted && !loading) || !oid_is_valid(funcoid) {
                return Ok(());
            }
            if !deleted {
                let mut arr = ptr::null_mut();
                let n: c_int = host_out(0, |output, err| {
                    sift_r3_drop_list_orphans(funcoid, INVALID_OID, &mut arr, output, err)
                })?;
                crate::c_host::sift_host_free(arr);
                if n == 0 {
                    return Ok(());
                }
            }
            let skip = sift_r3_drop_test_gate_and_mutant()?;
            if skip {
                return Ok(());
            }
            remove_orphans_impl(funcoid)?;
            host_result!(sift_r3_drop_cci())
        };
        crate::guard::run_ffi(eb, _f)
    }
}

/// # Safety
/// Caller must uphold the PostgreSQL backend context requirements.
pub unsafe fn sift_rs_col_track_init() -> Result<(), SiftError> {
    let mut in_xact = false;
    // SAFETY: registers xact callback and reads statement start ts.
    let stmt_ts = host_out(0i64, |output, err| unsafe {
        sift_r3_drop_init_callbacks(&mut in_xact, output, err)
    })?;
    if in_xact {
        // SAFETY: single-threaded backend state.
        let st = unsafe { &mut *DROP_ST.0.get() };
        st.loaded_stmt = stmt_ts;
    }
    Ok(())
}

/// # Safety
/// Caller must uphold the PostgreSQL backend context requirements.
pub unsafe fn sift_rs_col_track_orphans_main(xid: u32) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut run = false;
        let mut funcoid = INVALID_OID;
        let slot: *mut c_void = host_out(ptr::null_mut(), |output, err| {
            sift_r3_drop_worker_enter(xid, &mut run, &mut funcoid, output, err)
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
            let mut deadline = sift_r3_trk_now_us() + ORPHAN_RETRY_MAX_US;
            let mut nap_ms = ORPHAN_NAP_START_MS;
            let mut first = true;
            let mut last_seq = 0u64;

            loop {
                let mut seen_seq = 0u64;
                if !slot.is_null() {
                    let mut take_n: c_int = 0;
                    let mut new_work = false;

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

                    npending += take_n.max(0) as usize;
                    first = false;
                    if new_work {
                        nap_ms = ORPHAN_NAP_START_MS;
                        deadline = sift_r3_trk_now_us() + ORPHAN_RETRY_MAX_US;
                    }
                }
                if npending > 0 {
                    sift_pg_base::host_result!(sift_r3_drop_worker_wait_xids(
                        pending.as_ptr(),
                        npending as c_int
                    ))?;
                    npending = 0;
                    nap_ms = ORPHAN_NAP_START_MS;
                    deadline = sift_r3_trk_now_us() + ORPHAN_RETRY_MAX_US;
                }

                // One pass over orphan triggers.
                let mut arr = ptr::null_mut();
                let n: c_int = host_out(0, |output, err| {
                    sift_r3_drop_worker_list_orphans_tx(funcoid, &mut arr, output, err)
                })?;
                let orphans = take_triggers(arr, n);

                let mut busy = HashSet::new();
                let mut all = true;
                for t in &orphans {
                    if busy.contains(&t.relid) {
                        continue;
                    }
                    let done = sift_r3_drop_worker_drop_one(t.oid, t.relid, funcoid)?;
                    if !done {
                        busy.insert(t.relid);
                        all = false;
                    }
                }

                let now = sift_r3_trk_now_us();
                if !slot.is_null() {
                    let mut done = false;
                    let rerun = host_out(false, |output, err| {
                        sift_r3_drop_worker_check_done(
                            slot,
                            seen_seq,
                            all,
                            now >= deadline,
                            &mut done,
                            output,
                            err,
                        )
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
                sift_r3_drop_worker_nap(nap_ms)?;
                nap_ms = (nap_ms * 2).min(ORPHAN_NAP_CAP_MS);
            }
            Ok(())
        })();

        let mut eb_lv = SiftErrBuf::default();
        let _ = sift_r3_drop_worker_leave(&mut eb_lv);
        res
    }
}

/// # Safety
/// `out_n`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_convert(
    out_n: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let n: c_int = host_out(0, |output, heb| sift_r3_drop_convert_impl(output, heb))?;
            *out_n = n;
            Ok(())
        };
        crate::guard::run_ffi(eb, _f)
    }
}
