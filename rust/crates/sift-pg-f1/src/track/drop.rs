use super::orphan_queue::{
    drop_ask_orphans, drop_cci, drop_clean_heap_orphans, drop_cond_lock_delete, drop_delete_trigger,
    drop_finish_concurrent, drop_finish_keystore, drop_init_callbacks, drop_list_orphans, drop_on_dropping,
    drop_rel_exists, drop_test_gate_and_mutant, drop_top_xid, drop_track_func, drop_worker_enter, drop_xact_is_pre_end,
};
use super::orphan_worker::{
    drop_convert_impl, drop_worker_drop_one, drop_worker_leave, drop_worker_list_orphans_tx, drop_worker_nap,
    drop_worker_wait_xids,
};
use super::transaction_hooks::{sift_r3_trk_now_us, sift_r3_trk_recovery_in_progress};
use crate::abi::consts::XACT_EVENT_ABORT;
use crate::pg::externs::sift_catalog_write_ok;
use crate::track::{INVALID_OID, INVALID_XID, oid_is_valid, xid_is_valid};
use core::cell::RefCell;
use core::ffi::c_int;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use std::collections::HashSet;
const ORPHAN_RETRY_MAX_US: i64 = 30 * 1_000_000;
const ORPHAN_NAP_START_MS: i32 = 25;
const ORPHAN_NAP_CAP_MS: i32 = 250;
struct DropState {
    loaded_stmt: i64,
    concurrent_index: u32,
    concurrent_heap: u32,
}
impl DropState {
    const fn new() -> Self {
        Self { loaded_stmt: 0, concurrent_index: INVALID_OID, concurrent_heap: INVALID_OID }
    }
}
sift_pg_base::pg_backend_local! {
    static DROP_ST: RefCell<DropState> = const { RefCell::new(DropState::new()) };
}
pub fn clean_orphans_impl(heapoid: u32) -> Result<bool, SiftError> {
    if sift_r3_trk_recovery_in_progress() {
        return Ok(true);
    }
    let funcoid = drop_track_func(true)?;
    if !oid_is_valid(funcoid) {
        return Ok(true);
    }
    let list = drop_list_orphans(funcoid, heapoid)?;
    if list.is_empty() {
        return Ok(true);
    }
    let oids: Vec<u32> = list.iter().map(|t| t.oid).collect();
    let clean = drop_clean_heap_orphans(heapoid, funcoid, &oids)?;
    if !clean {
        drop_ask_orphans(INVALID_XID)?;
    }
    Ok(clean)
}
/// A held table leaves its triggers to a worker. If none can start they stay, inert, until a later `UPDATE` or
/// `DELETE` of the table asks again.
fn remove_orphans_impl(funcoid: u32) -> Result<(), SiftError> {
    let list = drop_list_orphans(funcoid, INVALID_OID)?;
    if !unsafe { sift_catalog_write_ok() } {
        if !list.is_empty() {
            drop_ask_orphans(drop_top_xid()?)?;
        }
        return Ok(());
    }
    let mut later = false;
    for t in &list {
        if !drop_cond_lock_delete(t.relid, t.oid, funcoid)? {
            later = true;
        }
    }
    drop_cci()?;
    if later {
        drop_ask_orphans(drop_top_xid()?)?;
    }
    Ok(())
}
pub extern "C" fn sift_rs_col_track_concurrent_valid() -> bool {
    DROP_ST.with(|cell| oid_is_valid(cell.borrow().concurrent_index))
}
pub fn sift_rs_col_track_delete_trigger(trigger: u32) -> Result<(), SiftError> {
    drop_delete_trigger(trigger)
}
pub fn sift_rs_col_track_dropping(indexoid: u32, heapoid: u32, concurrent: bool) -> Result<(), SiftError> {
    drop_on_dropping(indexoid, heapoid, concurrent)?;
    if concurrent {
        DROP_ST.with(|cell| {
            let mut st = cell.borrow_mut();
            st.concurrent_index = indexoid;
            st.concurrent_heap = heapoid;
        });
    }
    Ok(())
}
pub fn sift_rs_col_track_orphan_fired() -> Result<(), SiftError> {
    if sift_r3_trk_recovery_in_progress() {
        return Ok(());
    }
    drop_ask_orphans(INVALID_XID)
}
pub fn sift_rs_col_track_clean_orphans(heapoid: u32, out_clean: &mut bool) -> Result<(), SiftError> {
    *out_clean = clean_orphans_impl(heapoid)?;
    Ok(())
}
fn gone_xact_impl(event: c_int) -> Result<(), SiftError> {
    let (conc_idx, conc_heap, loaded_stmt) = DROP_ST.with(|cell| {
        let mut st = cell.borrow_mut();
        if event == XACT_EVENT_ABORT {
            st.concurrent_index = INVALID_OID;
            st.concurrent_heap = INVALID_OID;
        }
        if st.loaded_stmt != 0 && sift_pg_sys::pg::GetCurrentStatementStartTimestamp() != st.loaded_stmt {
            st.loaded_stmt = 0;
        }
        (st.concurrent_index, st.concurrent_heap, st.loaded_stmt)
    });
    if !drop_xact_is_pre_end(event) || sift_r3_trk_recovery_in_progress() {
        return Ok(());
    }
    if oid_is_valid(conc_idx) && !drop_rel_exists(conc_idx)? {
        drop_finish_concurrent(conc_heap)?;
        DROP_ST.with(|cell| {
            let mut st = cell.borrow_mut();
            st.concurrent_index = INVALID_OID;
            st.concurrent_heap = INVALID_OID;
        });
    }
    let deleted = drop_finish_keystore()?;
    let loading = loaded_stmt != 0 && xid_is_valid(sift_pg_sys::pg::GetTopTransactionIdIfAny());
    let funcoid = if deleted || loading { drop_track_func(true)? } else { INVALID_OID };
    if (!deleted && !loading) || !oid_is_valid(funcoid) {
        return Ok(());
    }
    if !deleted && drop_list_orphans(funcoid, INVALID_OID)?.is_empty() {
        return Ok(());
    }
    if drop_test_gate_and_mutant()? {
        return Ok(());
    }
    remove_orphans_impl(funcoid)?;
    drop_cci()
}
pub extern "C" fn sift_rs_col_track_gone_xact(event: c_int, eb: Option<&mut SiftErrBuf>) -> SiftStatus {
    unsafe { crate::guard::run_ffi(eb.map_or(core::ptr::null_mut(), core::ptr::from_mut), || gone_xact_impl(event)) }
}
pub fn sift_rs_col_track_init() -> Result<(), SiftError> {
    let (in_xact, stmt_ts) = drop_init_callbacks()?;
    if in_xact {
        DROP_ST.with(|cell| cell.borrow_mut().loaded_stmt = stmt_ts);
    }
    Ok(())
}
struct WorkerLeaveGuard;
impl Drop for WorkerLeaveGuard {
    fn drop(&mut self) {
        sift_pg_base::kept::keep_err(drop_worker_leave());
    }
}
pub fn sift_rs_col_track_orphans_main(xid: u32) -> Result<(), SiftError> {
    let Some((funcoid, slot)) = drop_worker_enter(xid)? else {
        return Ok(());
    };
    let _leave = WorkerLeaveGuard;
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
        if let Some(ref s) = slot {
            let (seq, taken, new_work) = s.take_work(first, &mut last_seq, &mut pending[npending..]);
            seen_seq = seq;
            npending += taken;
            first = false;
            if new_work {
                nap_ms = ORPHAN_NAP_START_MS;
                deadline = sift_r3_trk_now_us() + ORPHAN_RETRY_MAX_US;
            }
        }
        if npending > 0 {
            drop_worker_wait_xids(&pending[..npending])?;
            npending = 0;
            nap_ms = ORPHAN_NAP_START_MS;
            deadline = sift_r3_trk_now_us() + ORPHAN_RETRY_MAX_US;
        }
        let orphans = drop_worker_list_orphans_tx(funcoid)?;
        let mut busy = HashSet::new();
        let mut all = true;
        for t in &orphans {
            if busy.contains(&t.relid) {
                continue;
            }
            if !drop_worker_drop_one(t.oid, t.relid, funcoid)? {
                busy.insert(t.relid);
                all = false;
            }
        }
        let now = sift_r3_trk_now_us();
        if let Some(ref s) = slot {
            let (done, rerun) = s.check_done(seen_seq, all, now >= deadline)?;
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
        drop_worker_nap(nap_ms)?;
        nap_ms = (nap_ms * 2).min(ORPHAN_NAP_CAP_MS);
    }
    Ok(())
}
pub extern "C" fn sift_rs_col_track_convert(
    out_n: Option<&mut core::mem::MaybeUninit<c_int>>,
    eb: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(eb.map_or(core::ptr::null_mut(), core::ptr::from_mut), || {
            let count = drop_convert_impl()?;
            if let Some(out) = out_n {
                out.write(count);
            }
            Ok(())
        })
    }
}
