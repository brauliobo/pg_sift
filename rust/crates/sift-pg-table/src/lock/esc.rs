use crate::common::pg_hash_combine;
use crate::common::{SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB};
pub use crate::host::{sift_cache_limit_bytes, sift_xact_touch};
use crate::leaf::lock_page_acquire_top;
use core::cell::RefCell;
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::abi::consts::ACCESS_SHARE_LOCK;
pub use sift_pg_base::abi::consts::NO_LOCK;
pub use sift_pg_base::abi::consts::SIFT_ESC_PART_ALL;
pub use sift_pg_base::abi::consts_shared::SIFT_F2_SPLIT_LOCK_BLKNO;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::hash::hash_bytes;
use sift_pg_base::pg::externs::IsInParallelMode;
pub use sift_pg_base::pg::externs::{GetCurrentSubTransactionId, GetTopTransactionIdIfAny};
use sift_pg_sys::pg::GetCurrentTransactionNestLevel;
use sift_shm::RelFileLocator;
use sift_table_f2::lock::SIFT_ESC_STRIPES;
pub use sift_table_f2::lock::esc::{SIFT_ESC_FLAG_ACTIVE, SIFT_ESC_FLAG_PREPARED, SIFT_F2_ROW_2PC_LOCK_BLKNO};
pub use sift_table_f2::lock::esc_state::{
    DirArg, DirOp, EscSubRecord, LocalLock, SIFT_ROWLOCK_PART_TO_REL_AT_U32 as SIFT_ROWLOCK_PART_TO_REL_AT,
    SIFT_ROWLOCK_REL_ROW_CAP_U32 as SIFT_ROWLOCK_REL_ROW_CAP, SIFT_ROWLOCK_RETRY_ROWS_U32 as SIFT_ROWLOCK_RETRY_ROWS,
    SIFT_TOUCHED_CHUNK_ROWS, SIFT_TOUCHED_ROW_BYTES, esc_block_of as block_of, esc_key_block_of as key_block_of,
};
use std::collections::HashMap;
pub const ROW_SHARE_LOCK: c_int = 2;
pub use crate::types::CEscModes as CSiftEscModes;
pub use sift_pg_base::abi::consts::SHARE_LOCK;
use sift_pg_base::abi::consts::{ACCESS_EXCLUSIVE_LOCK, EXCLUSIVE_LOCK, ROW_EXCLUSIVE_LOCK};
#[derive(Debug, Default)]
pub struct EscState {
    pub shm: Option<RowLockShm>,
    pub pglm: bool,
    pub locks: Vec<LocalLock>,
    pub lock_idx: HashMap<(RelFileLocator, u64), usize>,
    pub sublog: Vec<EscSubRecord>,
}
sift_pg_base::pg_backend_local! {
    pub static ESC: RefCell<EscState> = RefCell::new(EscState::default());
}
pub use crate::leaf::lock::{
    RowLockShm, esc_attach_shm as sift_r3_esc_attach_shm, esc_backend_cache_kb as sift_r3_esc_backend_cache_kb,
    esc_max_locks_per_xact as sift_r3_esc_max_locks_per_xact, esc_max_prepared as sift_r3_esc_max_prepared,
    esc_page_lock_try as sift_r3_esc_page_lock_try, esc_page_unlock as sift_r3_esc_page_unlock,
    esc_rel_ids as sift_r3_esc_rel_ids, esc_reset_txn_cx as sift_r3_esc_reset_txn_cx,
    esc_temp_file_limit as sift_r3_esc_temp_file_limit, esc_xact_wait_try as sift_r3_esc_xact_wait_try,
    lock_2pc_present as sift_lock_2pc_present, sift_rowlock_txn_cx,
};
#[inline]
pub const fn intent_modes(mode: c_int) -> CSiftEscModes {
    match mode {
        0 => CSiftEscModes { row: ACCESS_SHARE_LOCK, key: NO_LOCK },
        1 => CSiftEscModes { row: ROW_SHARE_LOCK, key: NO_LOCK },
        2 => CSiftEscModes { row: ROW_EXCLUSIVE_LOCK, key: NO_LOCK },
        _ => CSiftEscModes { row: ROW_EXCLUSIVE_LOCK, key: ROW_EXCLUSIVE_LOCK },
    }
}
#[inline]
pub const fn coarse_modes(mode: c_int) -> CSiftEscModes {
    match mode {
        0 => CSiftEscModes { row: ACCESS_SHARE_LOCK, key: SHARE_LOCK },
        1 => CSiftEscModes { row: SHARE_LOCK, key: NO_LOCK },
        2 => CSiftEscModes { row: EXCLUSIVE_LOCK, key: NO_LOCK },
        _ => CSiftEscModes { row: ACCESS_EXCLUSIVE_LOCK, key: NO_LOCK },
    }
}
/// The page lock that keeps the two ways to lock rows apart. A transaction that does without the shared table holds it in
/// share mode to its end; who makes the table needs it exclusively. So no transaction uses the table beside one that does
/// not look into it.
const MODE_LOCK: (u32, u32, u32) = (0, 0, 0);
/// Makes the shared table, or returns `None` with the share lock held: this transaction locks its rows without the table.
/// The members of a parallel group do not block each other, so none of them makes the table while the group runs.
fn make_or_do_without() -> Result<Option<RowLockShm>, SiftError> {
    let (db, rel, blk) = MODE_LOCK;
    let mut alone = false;
    if !unsafe { IsInParallelMode() } {
        sift_r3_esc_page_lock_try(db, rel, blk, EXCLUSIVE_LOCK, true, &mut alone)?;
    }
    if !alone {
        lock_page_acquire_top(db, rel, blk, SHARE_LOCK)?;
        return sift_r3_esc_attach_shm(false);
    }
    let made = sift_r3_esc_attach_shm(true);
    let kept = if matches!(made, Ok(None)) { lock_page_acquire_top(db, rel, blk, SHARE_LOCK) } else { Ok(()) };
    sift_r3_esc_page_unlock(db, rel, blk, EXCLUSIVE_LOCK);
    kept.and(made)
}
pub fn attach_shm_impl(create: bool) -> Result<Option<RowLockShm>, SiftError> {
    let (known, pglm) = ESC.with(|cell| {
        let st = cell.borrow();
        (st.shm, st.pglm)
    });
    if known.is_some() || pglm {
        return Ok(known);
    }
    let mut shm = sift_r3_esc_attach_shm(false)?;
    if shm.is_none() && create {
        sift_xact_touch();
        shm = make_or_do_without()?;
    }
    ESC.with(|cell| {
        let mut st = cell.borrow_mut();
        st.shm = shm;
        st.pglm = create && shm.is_none();
    });
    Ok(shm)
}
pub fn sift_esc_stripe_of(loc: &RelFileLocator, part_id: u64) -> usize {
    // SAFETY: the bytes of a value that `loc` borrows; the record has no padding.
    let h = hash_bytes(unsafe { opt_slice(ptr::from_ref(loc).cast(), size_of::<RelFileLocator>()) });
    pg_hash_combine(h, (part_id ^ (part_id >> 32)) as u32) as usize % SIFT_ESC_STRIPES
}
fn known_shm() -> Option<RowLockShm> {
    ESC.with(|c| c.borrow().shm)
}
pub fn dir_apply(op: DirOp, a: &DirArg) -> bool {
    known_shm().is_some_and(|shm| shm.note_in_directory(op, a))
}
pub fn conflicting_xid(loc: &RelFileLocator, part_id: u64, want: CSiftEscModes) -> u32 {
    known_shm().and_then(|shm| shm.in_the_way(loc, part_id, want)).unwrap_or(0)
}
pub fn sift_esc_find_conflicting_xid(loc: &RelFileLocator, part_id: u64, mode: c_int) -> u32 {
    conflicting_xid(&*loc, part_id, intent_modes(mode))
}
pub fn sift_esc_drop_rel(loc: &RelFileLocator) {
    if let Some(shm) = known_shm() {
        shm.drop_from_directory(|its| its == loc);
    }
}
pub fn sift_esc_drop_db(db: u32) {
    if let Some(shm) = known_shm() {
        shm.drop_from_directory(|its| its.db_oid == db);
    }
}
pub fn ensure_lock(st: &mut EscState, loc: RelFileLocator, dbid: u32, relid: u32, part_id: u64) -> usize {
    if let Some(&idx) = st.lock_idx.get(&(loc, part_id)) {
        return idx;
    }
    if part_id != SIFT_ESC_PART_ALL {
        let _ = ensure_lock(st, loc, dbid, relid, SIFT_ESC_PART_ALL);
    }
    if st.locks.is_empty() {
        unsafe {
            let _ = sift_rowlock_txn_cx();
        }
    }
    let idx = st.locks.len();
    st.locks.push(LocalLock::new_empty(loc, dbid, relid, part_id));
    st.lock_idx.insert((loc, part_id), idx);
    idx
}
pub fn note_transition(st: &mut EscState, idx: usize) {
    unsafe {
        if GetCurrentTransactionNestLevel() <= 1 {
            return;
        }
        let sub = GetCurrentSubTransactionId();
        let l = st.locks[idx];
        if st.sublog.iter().rev().take_while(|r| r.subxid == sub).any(|r| r.loc == l.loc && r.part_id == l.part_id) {
            return;
        }
        st.sublog.push(EscSubRecord {
            loc: l.loc,
            part_id: l.part_id,
            subxid: sub,
            prev_intent: l.intent_mode,
            prev_esc: l.esc_mode,
            prev_held_max: l.held_max,
            prev_fast: l.fast_mode,
            prev_esc_sub: l.esc_sub,
            took_split_pin: false,
        });
    }
}
#[inline]
pub fn dir_arg_of(l: &LocalLock) -> DirArg {
    unsafe {
        DirArg {
            loc: l.loc,
            part_id: l.part_id,
            top: GetTopTransactionIdIfAny(),
            cur: 0,
            subxid: GetCurrentSubTransactionId(),
            mode: c_int::from(l.esc_mode.max(0)),
        }
    }
}
pub fn sift_esc_rel_is_escalated(loc: &RelFileLocator) -> bool {
    let locator = *loc;
    ESC.with(|cell| {
        let st = cell.borrow();
        st.lock_idx
            .get(&(locator, SIFT_ESC_PART_ALL))
            .is_some_and(|&i| st.locks[i].esc_mode >= 0 || st.locks[i].n_esc_parts > 0)
    })
}
pub fn sift_esc_note_tier1_acquire(loc: &RelFileLocator, part_id: u64, mode: c_int, new_row: bool) {
    let locator = *loc;
    ESC.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(&pi) = st.lock_idx.get(&(locator, part_id)) else {
            return;
        };
        let Some(&ri) = st.lock_idx.get(&(locator, SIFT_ESC_PART_ALL)) else {
            return;
        };
        if new_row {
            st.locks[pi].tier1_rows += 1;
            st.locks[ri].tier1_rows += 1;
        }
        let m = mode as i8;
        if m > st.locks[pi].held_max || m > st.locks[ri].held_max {
            note_transition(&mut st, pi);
            note_transition(&mut st, ri);
        }
        st.locks[pi].held_max = st.locks[pi].held_max.max(m);
        st.locks[ri].held_max = st.locks[ri].held_max.max(m);
    });
}
pub fn sift_esc_note_tier1_release(locator: RelFileLocator, part_id: u64, count: u32) {
    ESC.with(|cell| {
        let mut st = cell.borrow_mut();
        if let Some(&pi) = st.lock_idx.get(&(locator, part_id)) {
            st.locks[pi].tier1_rows = st.locks[pi].tier1_rows.saturating_sub(count);
        }
        if let Some(&ri) = st.lock_idx.get(&(locator, SIFT_ESC_PART_ALL)) {
            st.locks[ri].tier1_rows = st.locks[ri].tier1_rows.saturating_sub(count);
        }
    });
}
pub unsafe fn sift_esc_prepared_locks_possible(rel: *mut sift_abi::HostRel) -> Result<bool, SiftError> {
    unsafe {
        if sift_r3_esc_max_prepared() == 0 {
            return Ok(false);
        }
        let mut loc = RelFileLocator::default();
        let (mut dbid, mut relid) = (0u32, 0u32);
        sift_r3_esc_rel_ids(&*rel, &mut loc, &mut dbid, &mut relid);
        let shm = attach_shm_impl(true)?;
        let cur_epoch = shm.map_or(0, RowLockShm::prepared_epoch);
        Ok(ESC.with(|cell| {
            let mut st = cell.borrow_mut();
            let ri = ensure_lock(&mut st, loc, dbid, relid, SIFT_ESC_PART_ALL);
            let need_probe = st.locks[ri].prepared_probe == 0
                || (st.locks[ri].prepared_probe == 1 && shm.is_some() && cur_epoch != st.locks[ri].probe_epoch);
            if need_probe {
                st.locks[ri].probe_epoch = cur_epoch;
                let present = sift_lock_2pc_present(dbid, relid);
                st.locks[ri].prepared_probe = if present { 2 } else { 1 };
            }
            st.locks[ri].prepared_probe == 2
        }))
    }
}
pub fn sift_esc_prepared_ids(loc: &RelFileLocator, dbid: &mut u32, relid: &mut u32, first: &mut bool) -> bool {
    let locator = *loc;
    ESC.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(&ri) = st.lock_idx.get(&(locator, SIFT_ESC_PART_ALL)) else {
            return false;
        };
        let l = &mut st.locks[ri];
        *dbid = l.dbid;
        *relid = l.relid;
        *first = !l.prepared_marked;
        l.prepared_marked = true;
        true
    })
}
pub fn sift_esc_subxact_event(event: c_int, mysubid: u32, parentsubid: u32) {
    if event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB {
        return;
    }
    let abort = event == SUBXACT_EVENT_ABORT_SUB;
    let shm = ESC.with(|c| c.borrow().shm);
    let mut dir_ops: Vec<(DirOp, DirArg)> = Vec::new();
    let mut fast_restores: Vec<(usize, Option<u32>)> = Vec::new();
    let mut coarse_leaves: Vec<(RelFileLocator, u64)> = Vec::new();
    ESC.with(|cell| {
        let mut st = cell.borrow_mut();
        let mut first = st.sublog.len();
        while first > 0 && st.sublog[first - 1].subxid == mysubid {
            first -= 1;
        }
        let popped: Vec<EscSubRecord> = st.sublog.drain(first..).collect();
        for r in popped.iter().rev() {
            if abort {
                let Some(&li) = st.lock_idx.get(&(r.loc, r.part_id)) else {
                    continue;
                };
                let ri_opt = st.lock_idx.get(&(r.loc, SIFT_ESC_PART_ALL)).copied();
                let mut a = dir_arg_of(&st.locks[li]);
                a.mode = c_int::from(r.prev_esc.max(0));
                if r.prev_esc < 0 && st.locks[li].esc_mode >= 0 {
                    if st.locks[li].published {
                        dir_ops.push((DirOp::Remove, a));
                    }
                    if r.part_id != SIFT_ESC_PART_ALL
                        && let Some(ri) = ri_opt
                    {
                        st.locks[ri].n_esc_parts -= 1;
                    }
                    st.locks[li].published = false;
                    if st.locks[li].coarse_counted {
                        coarse_leaves.push((st.locks[li].loc, st.locks[li].part_id));
                        st.locks[li].coarse_counted = false;
                    }
                } else if r.prev_esc >= 0 && st.locks[li].esc_mode != r.prev_esc && st.locks[li].published {
                    dir_ops.push((DirOp::Mode, a));
                }
                if st.locks[li].fast_mode != r.prev_fast {
                    fast_restores.extend(
                        usize::try_from(st.locks[li].fast_slot)
                            .ok()
                            .map(|slot| (slot, u32::try_from(r.prev_fast).ok())),
                    );
                    st.locks[li].fast_mode = r.prev_fast;
                    if r.prev_fast < 0 {
                        st.locks[li].fast_slot = -1;
                    }
                }
                st.locks[li].esc_mode = r.prev_esc;
                st.locks[li].esc_sub = r.prev_esc_sub;
                st.locks[li].held_max = r.prev_held_max;
                st.locks[li].intent_mode = r.prev_intent;
                if r.took_split_pin
                    && let Some(ri) = ri_opt
                {
                    st.locks[ri].split_pinned = false;
                }
            } else if let Some(&li) = st.lock_idx.get(&(r.loc, r.part_id))
                && st.locks[li].esc_sub == mysubid
                && st.locks[li].esc_mode >= 0
            {
                st.locks[li].esc_sub = parentsubid;
                if st.locks[li].published {
                    let mut a = dir_arg_of(&st.locks[li]);
                    a.subxid = parentsubid;
                    dir_ops.push((DirOp::Retag, a));
                }
            }
        }
        if !abort {
            for mut r in popped {
                r.subxid = parentsubid;
                if let Some(existing) = st
                    .sublog
                    .iter_mut()
                    .rev()
                    .take_while(|x| x.subxid == parentsubid)
                    .find(|x| x.loc == r.loc && x.part_id == r.part_id)
                {
                    existing.took_split_pin |= r.took_split_pin;
                } else {
                    st.sublog.push(r);
                }
            }
        }
    });
    for (op, a) in dir_ops {
        let _ = dir_apply(op, &a);
    }
    if let Some(shm) = shm {
        for (loc, pid) in coarse_leaves {
            shm.coarse_leave(&loc, pid);
        }
        for (slot, prev) in fast_restores {
            shm.restore_intent(slot, prev);
        }
    }
}
