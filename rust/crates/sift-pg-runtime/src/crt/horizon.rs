use super::CFullTransactionId;
use crate::abi::consts::SIFT_F2_VACUUM_READ_LOCK_BLKNO;
use crate::crt::dispatch::{sift_subxact_callback, sift_xact_callback, sift_xact_touch};
use crate::crt::host::cb_sql::{hor_subxact_cb, hor_xact_cb};
use crate::crt::host::pg;
use crate::crt::host::pg_syms::sift_maint_standby_info;
use crate::crt::xid_cache::fxid_from_allowable_at;
use core::cell::RefCell;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_maint::horizon_holds::{HorizonHoldTable, VacuumHoldKey};
use sift_pg_base::pg::entry::run;
use sift_pg_base::pg::{HeavyLock, LockMode, OpenRel, PgError, RelFields, guard, xact};
use sift_pg_sys::pg::{
    FullTransactionId, GetOldestNonRemovableTransactionId, GlobalVisCheckRemovableFullXid, LockRelId,
    ReadNextFullTransactionId,
};
const fn hold_key(at: LockRelId) -> VacuumHoldKey {
    VacuumHoldKey { rel_id: at.relId, db_id: at.dbId }
}
/// Shared by all who read the manifest while its extents must stay. The one who frees extents looks for them.
const fn read_lock(at: LockRelId) -> HeavyLock {
    HeavyLock::page(at, SIFT_F2_VACUUM_READ_LOCK_BLKNO)
}
sift_pg_base::pg_backend_local! {
    static HORIZON: RefCell<HorizonHoldTable> = const { RefCell::new(HorizonHoldTable::new()) };
}
fn holds<T>(change: impl FnOnce(&mut HorizonHoldTable) -> T) -> T {
    HORIZON.with(|cell| change(&mut cell.borrow_mut()))
}
pub(crate) fn sift_rs_r3_horizon_xact_end() {
    holds(HorizonHoldTable::clear_all);
}
pub(crate) fn sift_rs_r3_horizon_subxact(is_abort: bool, my_subid: u32, parent_subid: u32) {
    holds(|held| held.on_subxact(is_abort, my_subid, parent_subid));
}
/// Asks `question` about the table of an index, or about the relation itself.
fn of_table<T>(index: &HostRel, question: impl FnOnce(&HostRel) -> T) -> Result<T, PgError> {
    let table = index.indexed_table().map(OpenRel::locked).transpose()?;
    guard(|| question(table.as_deref().unwrap_or(index)))
}
/// The oldest transaction whose deletes someone may still have to see.
pub(crate) fn oldest_needed(index: &HostRel) -> Result<u64, PgError> {
    // SAFETY: the table is open. The next number is read last, so that it is not older than the answer.
    of_table(index, |table| unsafe {
        let oldest = GetOldestNonRemovableTransactionId(table.as_ptr().cast());
        fxid_from_allowable_at(ReadNextFullTransactionId().value, oldest)
    })
}
fn removable(index: &HostRel, xid: u64) -> Result<bool, PgError> {
    // SAFETY: the table is open.
    of_table(index, |table| unsafe {
        GlobalVisCheckRemovableFullXid(table.as_ptr().cast(), FullTransactionId { value: xid })
    })
}
fn read_begin(index: &HostRel, pin: bool) -> Result<(), PgError> {
    let at = index.lock_id();
    let (lock, key) = (read_lock(at), hold_key(at));
    if !lock.held(LockMode::SHARE) {
        holds(|held| held.forget(key));
    }
    lock.acquire(LockMode::SHARE)?;
    sift_xact_touch();
    if !holds(|held| core::mem::replace(&mut held.callbacks_registered, true)) {
        sift_xact_callback(Some(hor_xact_cb), ptr::null_mut());
        sift_subxact_callback(Some(hor_subxact_cb), ptr::null_mut());
    }
    let Some((slot, needs_fence)) = holds(|held| held.slot_for(key, pin)) else { return Ok(()) };
    let fence = if needs_fence { oldest_needed(index)? } else { 0 };
    holds(|held| held.enter(slot, xact::current_subxact(), pin, fence));
    Ok(())
}
fn read_guard(index: &HostRel) -> Result<bool, PgError> {
    // SAFETY: reads this backend's MyProc xmin and statusFlags.
    let guarded = unsafe {
        let p = &*sift_pg_sys::pg::MyProc;
        p.xmin == 0 || (i32::from(p.statusFlags) & sift_pg_base::sys::pg_layout().proc_xmin_flags) != 0
    };
    if guarded {
        read_begin(index, true)?;
    }
    Ok(guarded)
}
fn others_read(at: LockRelId) -> Result<bool, PgError> {
    Ok(read_lock(at).try_hold(LockMode::EXCLUSIVE)?.is_none())
}
/// # Safety
/// `index` is an open relation.
pub unsafe fn sift_horizon_vacuum_reading(index: *mut HostRel) -> Result<bool, SiftError> {
    // SAFETY: the caller passes an open relation.
    let at = unsafe { &*index }.lock_id();
    Ok(read_lock(at).held(LockMode::SHARE) || others_read(at)?)
}
/// `None` when a reader is in the way. Otherwise the horizon that this session reads with, or 0 when it reads nothing.
///
/// # Safety
/// `index` is an open relation.
pub unsafe fn sift_horizon_vacuum_reading_other(index: *mut HostRel) -> Result<Option<u64>, SiftError> {
    // SAFETY: the caller passes an open relation.
    let at = unsafe { &*index }.lock_id();
    if others_read(at)? || xact::in_parallel_mode() {
        return Ok(None);
    }
    if !read_lock(at).held(LockMode::SHARE) {
        return Ok(Some(0));
    }
    Ok(holds(|held| held.own_fence(hold_key(at))))
}
/// # Safety
/// `index` is an open relation, and `err` is writable.
pub unsafe fn sift_rs_r3_horizon_vac_acquire(index: *mut HostRel, pin: bool, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: the caller upholds the same contract.
    settle(read_begin(unsafe { &*index }, pin), unsafe { &mut *err })
}
/// # Safety
/// `index` is an open relation, and the other pointers are writable.
pub unsafe fn sift_rs_r3_horizon_read_guard(index: &HostRel, guarded: *mut bool, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: the caller upholds the same contract.
    settle(read_guard(index).map(|yes| unsafe { *guarded = yes }), unsafe { &mut *err })
}
/// # Safety
/// `index` is an open relation, and the other pointers are writable.
pub unsafe fn sift_r3_host_horizon_removable(
    index: &HostRel,
    xid: u64,
    gone: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: the caller upholds the same contract.
    settle(removable(index, xid).map(|yes| unsafe { *gone = yes }), unsafe { &mut *err })
}
fn settle(result: Result<(), PgError>, err: &mut SiftErrBuf) -> SiftStatus {
    match result {
        Ok(()) => SiftStatus::Ok,
        Err(error) => unsafe { sift_pg_base::guard::write_error(err, &error.into()) },
    }
}
/// # Safety
/// PostgreSQL or C calls it with an open relation, from a frame without values that need `Drop`.
pub unsafe extern "C" fn sift_horizon(index: *mut HostRel) -> CFullTransactionId {
    // SAFETY: the caller upholds the same contract.
    unsafe { run(index, || Ok(CFullTransactionId { value: oldest_needed(&*index)? })) }
}
/// # Safety
/// PostgreSQL or C calls it with an open relation, from a frame without values that need `Drop`.
pub unsafe fn sift_horizon_removable(index: &HostRel, xid: CFullTransactionId) -> bool {
    // SAFETY: the caller upholds the same contract.
    unsafe { run(index.as_ptr(), || removable(&*index, xid.value)) }
}
/// # Safety
/// PostgreSQL or C calls it with an open relation, from a frame without values that need `Drop`.
pub unsafe extern "C" fn sift_horizon_vacuum_read_begin(index: *mut HostRel) {
    // SAFETY: the caller upholds the same contract.
    unsafe { run(index, || read_begin(&*index, false)) }
}
/// # Safety
/// PostgreSQL or C calls it with an open relation, from a frame without values that need `Drop`.
pub extern "C" fn sift_horizon_vacuum_read_pin(index: Option<&HostRel>) {
    let Some(index) = index else { return };
    unsafe { run(index.as_ptr(), || read_begin(index, true)) }
}
/// # Safety
/// PostgreSQL or C calls it with an open relation, from a frame without values that need `Drop`.
pub unsafe extern "C" fn sift_horizon_read_guard(index: *mut HostRel) -> bool {
    let Some(index) = (unsafe { index.as_ref() }) else { return false };
    unsafe { run(index.as_ptr(), || read_guard(index)) }
}
/// # Safety
/// `index` is an open relation.
pub unsafe extern "C" fn sift_horizon_vacuum_read_end(index: *mut HostRel) {
    let Some(index) = (unsafe { index.as_ref() }) else { return };
    let at = index.lock_id();
    holds(|held| held.release(hold_key(at), false));
    read_lock(at).release(LockMode::SHARE);
}
/// Ends a read of a relation that may be closed, and whose lock an error may have taken away.
pub extern "C" fn sift_horizon_vacuum_read_end_lockrel(at: LockRelId) {
    holds(|held| held.release(hold_key(at), true));
    if read_lock(at).held(LockMode::SHARE) {
        read_lock(at).release(LockMode::SHARE);
    }
}
/// # Safety
/// `index` is an open relation.
pub unsafe extern "C" fn sift_horizon_read_unguard(index: *mut HostRel, guarded: bool) {
    if guarded {
        // SAFETY: the caller passes an open relation.
        unsafe { sift_horizon_vacuum_read_end(index) };
    }
}
pub extern "C" fn sift_standby_replay_floor() -> u64 {
    let mut floor = u64::MAX;
    // SAFETY: both arguments may be written, and the first may be null.
    unsafe { sift_maint_standby_info(ptr::null_mut(), &mut floor) };
    floor
}
pub fn sift_standby_feedback_horizon() -> CFullTransactionId {
    CFullTransactionId { value: pg::sift_crt_pg_standby_xmin() }
}
