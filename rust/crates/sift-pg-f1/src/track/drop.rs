use crate::guard::opt_slice;
use crate::track::{
    INVALID_OID, INVALID_XID, TrackTriggerC, oid_is_valid, sift_r3_trk_now_us,
    sift_r3_trk_recovery_in_progress, xid_is_valid,
};
use core::cell::UnsafeCell;
use core::ffi::c_int;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use std::collections::HashSet;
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
unsafe impl Sync for SyncDrop {}
static DROP_ST: SyncDrop = SyncDrop(UnsafeCell::new(DropState::new()));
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
use crate::pg::externs::sift_catalog_write_ok;
pub fn clean_orphans_impl(heapoid: u32) -> Result<bool, SiftError> {
    unsafe {
        if sift_r3_trk_recovery_in_progress() {
            return Ok(true);
        }
        let funcoid = sift_r3_drop_track_func(true)?;
        if !oid_is_valid(funcoid) {
            return Ok(true);
        }
        let (arr, n) = sift_r3_drop_list_orphans(funcoid, heapoid)?;
        if n <= 0 || arr.is_null() {
            crate::c::sift_host_free(arr);
            return Ok(true);
        }
        let oids: Vec<u32> = crate::guard::opt_slice(arr, n.max(0) as usize)
            .iter()
            .map(|t| t.oid)
            .collect();
        crate::c::sift_host_free(arr);
        let clean = sift_r3_drop_clean_heap_orphans(heapoid, funcoid, &oids)?;
        if !clean {
            sift_r3_drop_ask_orphans(INVALID_XID)?;
        }
        Ok(clean)
    }
}
unsafe fn take_triggers(arr: *mut TrackTriggerC, n: c_int) -> Vec<TrackTriggerC> {
    let out = unsafe { opt_slice(arr, n.max(0) as usize) }.to_vec();
    unsafe { crate::c::sift_host_free(arr) };
    out
}
fn remove_orphans_impl(funcoid: u32) -> Result<(), SiftError> {
    unsafe {
        let (arr, n) = sift_r3_drop_list_orphans(funcoid, INVALID_OID)?;
        let list = take_triggers(arr, n);
        if !sift_catalog_write_ok() {
            if !list.is_empty() {
                sift_r3_drop_ask_orphans(sift_r3_drop_top_xid()?)?;
            }
            return Ok(());
        }
        let mut later = false;
        for t in &list {
            if !sift_r3_drop_cond_lock_delete(t.relid, t.oid, funcoid)? {
                later = true;
            }
        }
        sift_r3_drop_cci()?;
        if later {
            sift_r3_drop_ask_orphans(sift_r3_drop_top_xid()?)?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_col_track_concurrent_valid() -> bool {
    let st = unsafe { &*DROP_ST.0.get() };
    oid_is_valid(st.concurrent_index)
}
pub unsafe fn sift_rs_col_track_delete_trigger(trigger: u32) -> Result<(), SiftError> {
    unsafe { sift_r3_drop_delete_trigger(trigger) }
}
pub unsafe fn sift_rs_col_track_dropping(
    indexoid: u32,
    heapoid: u32,
    concurrent: bool,
) -> Result<(), SiftError> {
    unsafe {
        sift_r3_drop_on_dropping(indexoid, heapoid, concurrent)?;
        if concurrent {
            let st = &mut *DROP_ST.0.get();
            st.concurrent_index = indexoid;
            st.concurrent_heap = heapoid;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_col_track_orphan_fired() -> Result<(), SiftError> {
    if sift_r3_trk_recovery_in_progress() {
        return Ok(());
    }
    unsafe { sift_r3_drop_ask_orphans(INVALID_XID) }
}
pub fn sift_rs_col_track_clean_orphans(
    heapoid: u32,
    out_clean: &mut bool,
) -> Result<(), SiftError> {
    *out_clean = clean_orphans_impl(heapoid)?;
    Ok(())
}
pub unsafe extern "C" fn sift_rs_col_track_gone_xact(
    event: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(eb, || {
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
            if oid_is_valid(st.concurrent_index) && !sift_r3_drop_rel_exists(st.concurrent_index)? {
                sift_r3_drop_finish_concurrent(st.concurrent_heap)?;
                st.concurrent_index = INVALID_OID;
                st.concurrent_heap = INVALID_OID;
            }
            let deleted = sift_r3_drop_finish_keystore()?;
            let loading = st.loaded_stmt != 0 && xid_is_valid(sift_r3_drop_top_xid_if_any());
            let funcoid = if deleted || loading {
                sift_r3_drop_track_func(true)?
            } else {
                INVALID_OID
            };
            if (!deleted && !loading) || !oid_is_valid(funcoid) {
                return Ok(());
            }
            if !deleted {
                let (arr, n) = sift_r3_drop_list_orphans(funcoid, INVALID_OID)?;
                crate::c::sift_host_free(arr);
                if n == 0 {
                    return Ok(());
                }
            }
            if sift_r3_drop_test_gate_and_mutant()? {
                return Ok(());
            }
            remove_orphans_impl(funcoid)?;
            sift_r3_drop_cci()
        })
    }
}
pub unsafe fn sift_rs_col_track_init() -> Result<(), SiftError> {
    unsafe {
        let (in_xact, stmt_ts) = sift_r3_drop_init_callbacks()?;
        if in_xact {
            (*DROP_ST.0.get()).loaded_stmt = stmt_ts;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_col_track_orphans_main(xid: u32) -> Result<(), SiftError> {
    unsafe {
        let Some((funcoid, slot)) = sift_r3_drop_worker_enter(xid)? else {
            return Ok(());
        };
        let res: Result<(), SiftError> = (|| {
            let mut pending = [0u32; 9];
            let mut npending = 0usize;
            if xid_is_valid(xid) {
                pending[0] = xid;
                npending = 1;
            }
            let mut deadline = sift_r3_trk_now_us() + ORPHAN_RETRY_MAX_US;
            let mut nap_ms = ORPHAN_NAP_START_MS;
            let (mut first, mut last_seq) = (true, 0u64);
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
                        (pending.len() - npending) as i32,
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
                    sift_r3_drop_worker_wait_xids(&pending[..npending])?;
                    npending = 0;
                    nap_ms = ORPHAN_NAP_START_MS;
                    deadline = sift_r3_trk_now_us() + ORPHAN_RETRY_MAX_US;
                }
                let (arr, n) = sift_r3_drop_worker_list_orphans_tx(funcoid)?;
                let orphans = take_triggers(arr, n);
                let mut busy = HashSet::new();
                let mut all = true;
                for t in &orphans {
                    if busy.contains(&t.relid) {
                        continue;
                    }
                    if !sift_r3_drop_worker_drop_one(t.oid, t.relid, funcoid)? {
                        busy.insert(t.relid);
                        all = false;
                    }
                }
                let now = sift_r3_trk_now_us();
                if !slot.is_null() {
                    let (done, rerun) =
                        sift_r3_drop_worker_check_done(slot, seen_seq, all, now >= deadline)?;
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
        let _ = sift_r3_drop_worker_leave();
        res
    }
}
pub unsafe extern "C" fn sift_rs_col_track_convert(
    out_n: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(eb, || {
            *out_n = sift_r3_drop_convert_impl()?;
            Ok(())
        })
    }
}
