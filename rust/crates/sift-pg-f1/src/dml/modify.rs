//! Deletes, updates and locks single rows of a table.
use crate::abi::consts::{SIFT_TBL_REC_DEAD, SIFT_TBL_REC_SPEC, SIFT_TOMB_UPDATE};
use crate::consts::SIFT_TOMB_LOCK;
use crate::dml::core::store_tuple_free_rs;
use crate::dml::leaf::{SIFT_TBL_OPT_HOT_UPDATE, key_tid, tid_key};
use crate::dml::mvcc::CSiftTblRowVer;
use crate::dml::open_table::{F1Table, TombStamp};
use crate::pg::externs::{heap_free_minimal_tuple, sift_r3_host_rel_oid};
use crate::table::am::leaf::detoast_slot_tuple_rs;
use crate::table::am::wal::{check_publication_res, log_change};
use crate::table::common::{
    LOCK_TUPLE_EXCLUSIVE, LOCK_WAIT_BLOCK, TABLE_ERR_LOCK_NOT_AVAILABLE, TABLE_ERR_SERIALIZATION_FAILURE, raise_pg_err,
    tbl_pg_val, tbl_pg_void,
};
use crate::table::f2::leaf_fast::{follow_update, moved_key};
use crate::table::f2::pg as host;
use crate::table::leaf::dml::{SIFT_TBL_ACT_DELETE, SIFT_TBL_ACT_INSERT, SIFT_TBL_ACT_UPDATE, TU_ALL, TU_NONE};
use crate::table::lock::row::TUPLE_LOCK_FLAG_FIND_LAST_VERSION;
use crate::tomb::tomb::CSiftTomb;
use core::ffi::c_int;
use core::marker::PhantomData;
use core::ptr::{self, NonNull};
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, HostSlot, HostSnap};
use sift_host::SiftError;
use sift_pg_col::host::types::SIFT_TOMB_DELETE;
use sift_pg_sys::pg::{ItemPointerSet, MinimalTupleData, TM_FailureData, TupleTableSlot};
use sift_table_f1::core_gscan_engine::{
    TM_DELETED, TM_OK, TM_UPDATED, TombClaimAction, TombClaimOpts, TombDelState, eval_tomb_claim,
};
const XLTW_DELETE: i32 = 3;
const XLTW_LOCK: i32 = 4;
const TOMB_HOT: u16 = 1;
/// How a command claims a row that others may be changing.
#[derive(Clone, Copy)]
struct ClaimPolicy {
    cid: u32,
    wait: bool,
    wait_policy: c_int,
    locking: bool,
}
/// The answer to a claim.
enum Claim {
    /// The row lock is held.
    Held {
        row: CSiftTblRowVer,
        locked_before: bool,
    },
    Refused(c_int),
}
fn report(failure: &mut TM_FailureData, tid: CItemPointerData, xmax: u32, cmax: u32) {
    ItemPointerSet(&mut failure.ctid, tid.block(), tid.ip_posid);
    failure.xmax = xmax;
    failure.cmax = cmax;
}
fn release(t: &mut F1Table<'_>, tid: CItemPointerData, row: &mut CSiftTblRowVer) -> Result<(), SiftError> {
    drop(row.tuple.take());
    t.unlock_row(tid)
}
fn refusal(sqlstate: c_int, message: &str) -> SiftError {
    raise_pg_err(sqlstate, message, None, None)
}
fn claim(
    t: &mut F1Table<'_>,
    tid: CItemPointerData,
    policy: ClaimPolicy,
    failure: &mut TM_FailureData,
) -> Result<Claim, SiftError> {
    t.defrag_tick()?;
    loop {
        t.lock_row(tid)?;
        t.sync()?;
        let Some(mut row) = t.find(tid)? else {
            t.unlock_row(tid)?;
            if policy.locking {
                report(failure, tid, 0, 0);
                return Ok(Claim::Refused(TM_DELETED));
            }
            let (block, pos, name) = (tid.block(), tid.ip_posid, t.name());
            return Err(refusal(0, &format!("attempted to modify invisible tuple ({block},{pos}) of \"{name}\"")));
        };
        let del = t.deletion(row.key)?;
        report(failure, tid, del.xid, del.cid);
        let action = eval_tomb_claim(
            TombDelState { state: del.state as i32, xid: del.xid, cid: del.cid, succ: del.succ },
            TombClaimOpts {
                lockxid: del.lockxid,
                cid: policy.cid,
                wait: policy.wait,
                wait_policy: policy.wait_policy,
                locking: policy.locking,
            },
        );
        if matches!(action, TombClaimAction::Acquired) {
            return Ok(Claim::Held { row, locked_before: del.self_locked });
        }
        release(t, tid, &mut row)?;
        match action {
            TombClaimAction::Acquired => {}
            TombClaimAction::ReturnTm(result) => return Ok(Claim::Refused(result)),
            TombClaimAction::Updated { succ } => {
                let next = key_tid(succ);
                ItemPointerSet(&mut failure.ctid, next.block(), next.ip_posid);
                return Ok(Claim::Refused(TM_UPDATED));
            }
            TombClaimAction::LockNotAvailable => {
                let message = format!("could not obtain lock on row in relation \"{}\"", t.name());
                return Err(refusal(TABLE_ERR_LOCK_NOT_AVAILABLE, &message));
            }
            TombClaimAction::InvariantSelfDeleted => {
                let message = format!("attempted to modify a tuple deleted by an earlier command of \"{}\"", t.name());
                return Err(refusal(0, &message));
            }
            TombClaimAction::WaitXid(xid) => {
                failure.xmax = xid;
                let reason = if policy.locking { XLTW_LOCK } else { XLTW_DELETE };
                host::wait_xact(t.rel(), &mut { tid }, xid, reason)?;
            }
        }
    }
}
/// Claims a row that the command also saw in its crosscheck snapshot.
fn claim_for_change(
    t: &mut F1Table<'_>,
    tid: CItemPointerData,
    policy: ClaimPolicy,
    crosscheck: Option<&HostSnap>,
    failure: &mut TM_FailureData,
) -> Result<Claim, SiftError> {
    let mut claimed = claim(t, tid, policy, failure)?;
    if let (Claim::Held { row, .. }, Some(crosscheck)) = (&mut claimed, crosscheck) {
        if !t.sees(crosscheck, row)? {
            release(t, tid, row)?;
            return Ok(Claim::Refused(TM_UPDATED));
        }
    }
    Ok(claimed)
}
fn is_published(t: &F1Table<'_>) -> Result<bool, SiftError> {
    // SAFETY: the table is open.
    unsafe { check_publication_res(t.rel()) }
}
fn check_conflict(t: &F1Table<'_>) -> Result<(), SiftError> {
    host::check_conflict(t.rel(), ptr::null_mut(), INVALID_BLOCK_NUMBER)
}
fn delete(
    t: &mut F1Table<'_>,
    tid: CItemPointerData,
    row: &mut CSiftTblRowVer,
    cid: u32,
    moved: bool,
    published: bool,
) -> Result<(), SiftError> {
    let (kind, succ) = if moved { (i32::from(SIFT_TOMB_UPDATE), moved_key()?) } else { (SIFT_TOMB_DELETE, 0) };
    t.add_tomb(tid_key(tid), TombStamp { xid: host::current_xid()?, cid, kind }, succ)?;
    check_conflict(t)?;
    if published {
        t.read_tuple(tid, row)?;
        // SAFETY: the table is open, and the row has its tuple.
        unsafe { log_change(t.rel(), SIFT_TBL_ACT_DELETE as i32, ptr::null_mut(), row.tuple_ref()?.as_ptr()) }?;
    }
    host::count_delete(t.rel())
}
/// The minimal tuple of a slot, freed when it is a copy, tied to the slot's lifetime otherwise.
struct SlotTuple<'s> {
    tuple: NonNull<MinimalTupleData>,
    copied: bool,
    _slot: PhantomData<&'s HostSlot>,
}
impl<'s> SlotTuple<'s> {
    fn read(t: &F1Table<'_>, slot: &'s mut HostSlot) -> Result<Self, SiftError> {
        let (tuple, copied) = detoast_slot_tuple_rs(t.rel(), ptr::from_mut(slot))?;
        let tuple =
            NonNull::new(tuple.cast()).ok_or_else(|| SiftError::invariant("detoast_slot_tuple returned null"))?;
        Ok(Self { tuple, copied, _slot: PhantomData })
    }
    fn as_ptr(&self) -> *mut MinimalTupleData {
        self.tuple.as_ptr()
    }
    fn bytes(&self) -> &[u8] {
        let t_len =
            crate::table::f2::leaf::tbl_q(crate::table::f2::leaf::Q_WAL_NEWLEN, self.as_ptr().cast(), ptr::null(), 0)
                as usize;
        // SAFETY: `self.tuple` is a live minimal tuple of `t_len` bytes.
        unsafe { sift_pg_base::guard::opt_slice(self.as_ptr().cast::<u8>(), t_len) }
    }
}
impl Drop for SlotTuple<'_> {
    fn drop(&mut self) {
        if self.copied {
            // SAFETY: this value owns the copy.
            unsafe { heap_free_minimal_tuple(self.as_ptr().cast()) };
        }
    }
}
/// True when no index sees a difference between the row and its new tuple.
fn is_hot(
    t: &mut F1Table<'_>,
    tid: CItemPointerData,
    row: &mut CSiftTblRowVer,
    new: &SlotTuple<'_>,
) -> Result<bool, SiftError> {
    if !t.option(SIFT_TBL_OPT_HOT_UPDATE) {
        return Ok(false);
    }
    let indexed = host::hot_attrs(t.rel())?;
    if !indexed.ok {
        return Ok(false);
    }
    t.read_tuple(tid, row)?;
    let attrs = indexed.attrs.cast();
    Ok(crate::table::f2::tuple::hot_unchanged(t.rel(), attrs, row.tuple_ref()?.as_ptr().cast(), new.as_ptr().cast())?
        != 0)
}
/// Appends the row of `slot` as the successor of `old`; true when the indexes need no entry.
fn update(
    t: &mut F1Table<'_>,
    old: CItemPointerData,
    row: &mut CSiftTblRowVer,
    slot: &mut HostSlot,
    cid: u32,
    published: bool,
) -> Result<bool, SiftError> {
    let new = SlotTuple::read(t, slot)?;
    let hot = is_hot(t, old, row, &new)?;
    let stamp = TombStamp { xid: host::current_xid()?, cid, kind: i32::from(SIFT_TOMB_UPDATE) };
    let flags = if hot { TOMB_HOT } else { 0 };
    let mut replaced =
        CSiftTomb { key: tid_key(old), xid: stamp.xid, cid, kind: SIFT_TOMB_UPDATE, flags, seq: 0, succ: 0 };
    let tid = t.append(new.bytes(), stamp, &mut replaced)?;
    if published {
        t.read_tuple(old, row)?;
        // SAFETY: the table is open, and both tuples live.
        unsafe { log_change(t.rel(), SIFT_TBL_ACT_UPDATE as i32, new.as_ptr(), row.tuple_ref()?.as_ptr()) }?;
    }
    drop(new);
    // SAFETY: `slot` is a live `TupleTableSlot` and `t.rel()` is open.
    unsafe {
        let pg_slot = &mut *ptr::from_mut(slot).cast::<TupleTableSlot>();
        ItemPointerSet(&mut pg_slot.tts_tid, tid.block(), tid.ip_posid);
        pg_slot.tts_tableOid = sift_r3_host_rel_oid(t.rel());
    }
    check_conflict(t)?;
    host::count_update(t.rel(), hot, false)?;
    Ok(hot)
}
/// Locks the row, following its updates when asked, and stores it in `slot`.
fn lock(
    t: &mut F1Table<'_>,
    tid: &mut CItemPointerData,
    slot: &mut HostSlot,
    policy: ClaimPolicy,
    follow: bool,
    failure: &mut TM_FailureData,
) -> Result<c_int, SiftError> {
    failure.traversed = false;
    loop {
        match claim(t, *tid, policy, failure)? {
            Claim::Refused(TM_UPDATED) if follow => {
                let message = match follow_update(ptr::from_mut(failure).cast(), ptr::from_mut(tid).cast())? {
                    0 => continue,
                    1 => "tuple to be locked was already moved to another partition due to concurrent update",
                    _ => "could not serialize access due to concurrent update",
                };
                return Err(refusal(TABLE_ERR_SERIALIZATION_FAILURE, message));
            }
            Claim::Refused(result) => return Ok(result),
            Claim::Held { mut row, locked_before } => {
                if !locked_before {
                    let kind = i32::from(SIFT_TOMB_LOCK);
                    let stamp = TombStamp { xid: host::current_xid()?, cid: policy.cid, kind };
                    t.add_tomb(tid_key(*tid), stamp, 0)?;
                }
                t.unlock_row(*tid)?;
                t.read_tuple(*tid, &mut row)?;
                store_tuple_free_rs(slot, row.take_tuple()?)?;
                return Ok(TM_OK);
            }
        }
    }
}
/// Keeps or drops a row that was inserted before its unique indexes agreed.
fn complete_speculative(t: &mut F1Table<'_>, slot: &mut HostSlot, keep: bool) -> Result<(), SiftError> {
    // SAFETY: `slot` is a live `TupleTableSlot`.
    let pg_tid = unsafe { (*ptr::from_mut(slot).cast::<TupleTableSlot>()).tts_tid };
    let tid =
        CItemPointerData { bi_hi: pg_tid.ip_blkid.bi_hi, bi_lo: pg_tid.ip_blkid.bi_lo, ip_posid: pg_tid.ip_posid };
    if !keep {
        t.flag_record(tid, SIFT_TBL_REC_DEAD, 0)?;
        return host::count_delete(t.rel());
    }
    t.flag_record(tid, 0, SIFT_TBL_REC_SPEC)?;
    if is_published(t)? {
        let tuple = SlotTuple::read(t, slot)?;
        // SAFETY: the slot holds the row, and the table is open.
        unsafe { log_change(t.rel(), SIFT_TBL_ACT_INSERT as i32, tuple.as_ptr(), ptr::null_mut())? };
    }
    Ok(())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f1_tuple_delete_rs(
    rel: *mut HostRel,
    tid: *const CItemPointerData,
    cid: u32,
    _snap: *mut HostSnap,
    crosscheck: *mut HostSnap,
    wait: bool,
    failure: *mut TM_FailureData,
    moved: bool,
) -> c_int {
    // SAFETY: PostgreSQL passes an open table, a row address, live snapshots and a record for the failure.
    unsafe {
        tbl_pg_val(rel, || {
            let (mut t, tid) = (F1Table::open(&*rel)?, *tid);
            let published = is_published(&t)?;
            let policy = ClaimPolicy { cid, wait, wait_policy: LOCK_WAIT_BLOCK, locking: false };
            match claim_for_change(&mut t, tid, policy, crosscheck.as_ref(), &mut *failure)? {
                Claim::Refused(result) => Ok(result),
                Claim::Held { mut row, .. } => {
                    delete(&mut t, tid, &mut row, cid, moved, published)?;
                    release(&mut t, tid, &mut row)?;
                    Ok(TM_OK)
                }
            }
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f1_tuple_update_rs(
    rel: *mut HostRel,
    tid: *const CItemPointerData,
    slot: *mut HostSlot,
    cid: u32,
    _snap: *mut HostSnap,
    crosscheck: *mut HostSnap,
    wait: bool,
    failure: *mut TM_FailureData,
    lock_mode: *mut c_int,
    index_updates: *mut c_int,
) -> c_int {
    // SAFETY: as for a delete; the slot holds the new row, and both results have a place.
    unsafe {
        tbl_pg_val(rel, || {
            let old = *tid;
            *lock_mode = LOCK_TUPLE_EXCLUSIVE;
            *index_updates = TU_ALL;
            let mut t = F1Table::open(&*rel)?;
            let published = is_published(&t)?;
            let policy = ClaimPolicy { cid, wait, wait_policy: LOCK_WAIT_BLOCK, locking: false };
            match claim_for_change(&mut t, old, policy, crosscheck.as_ref(), &mut *failure)? {
                Claim::Refused(result) => Ok(result),
                Claim::Held { mut row, .. } => {
                    if update(&mut t, old, &mut row, &mut *slot, cid, published)? {
                        *index_updates = TU_NONE;
                    }
                    release(&mut t, old, &mut row)?;
                    Ok(TM_OK)
                }
            }
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f1_tuple_lock_rs(
    rel: *mut HostRel,
    tid: *mut CItemPointerData,
    _snap: *mut HostSnap,
    slot: *mut HostSlot,
    cid: u32,
    _mode: c_int,
    wait_policy: c_int,
    flags: u8,
    failure: *mut TM_FailureData,
) -> c_int {
    // SAFETY: as for a delete; the slot is for rows of the table.
    unsafe {
        tbl_pg_val(rel, || {
            let policy = ClaimPolicy { cid, wait: true, wait_policy, locking: true };
            let follow = flags & TUPLE_LOCK_FLAG_FIND_LAST_VERSION != 0;
            lock(&mut F1Table::open(&*rel)?, &mut *tid, &mut *slot, policy, follow, &mut *failure)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f1_complete_spec_rs(rel: *mut HostRel, slot: *mut HostSlot, _token: u32, keep: bool) {
    // SAFETY: PostgreSQL passes an open table and the slot of the inserted row.
    unsafe { tbl_pg_void(rel, || complete_speculative(&mut F1Table::open(&*rel)?, &mut *slot, keep)) };
}
pub unsafe extern "C" fn sift_tbl_f1_chain_end(
    rel: *mut HostRel,
    tid: u64,
    xmin: *mut u32,
    cmin: *mut u32,
    xmax: *mut u32,
    cmax: *mut u32,
) -> bool {
    // SAFETY: the caller passes an open table and four places for the result.
    unsafe {
        tbl_pg_val(rel, || {
            let ends = F1Table::open(&*rel)?.chain_end(tid)?;
            let found = ends.is_some();
            let ends = ends.unwrap_or_default();
            (*xmin, *cmin) = ends.inserted;
            (*xmax, *cmax) = ends.ended;
            Ok(found)
        })
    }
}
