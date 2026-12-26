//! Live C-ABI cutover for `src/table/f2/lock/esc.c`, backed by `sift-table-f2::lock`.

pub(crate) use crate::pg::externs::GetCurrentSubTransactionId;
pub(crate) use crate::pg::externs::GetCurrentTransactionId;
pub(crate) use crate::pg::externs::GetTopTransactionIdIfAny;
pub(crate) use crate::r3_core_ffi::cachebudget_evict::sift_cache_limit_bytes;
pub(crate) use crate::r3_core_ffi::dispatch::sift_xact_touch;
pub(crate) use crate::tbc_rest_ffi::tbl_fast_intent::{
    sift_esc_coarse_enter, sift_esc_coarse_leave, sift_esc_dir_cap, sift_esc_dir_drop,
    sift_esc_dir_reap, sift_esc_entries, sift_esc_in_the_way, sift_fast_intent_conflict,
    sift_fast_intent_release_all, sift_fast_intent_restore, sift_fast_intent_set,
};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use std::collections::HashMap;

use sift_shm::RelFileLocator;

use crate::c_host::sift_host_hash_bytes;
use crate::table::common::pg_hash_combine;
use crate::table::common::{SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB};

const SIFT_ESC_STRIPES: u32 = 16;

pub(crate) use crate::abi::consts::SIFT_ESC_PART_ALL;
pub(crate) const SIFT_ROWLOCK_PART_TO_REL_AT: u32 = 16;
pub(crate) const SIFT_ROWLOCK_RETRY_ROWS: u32 = 256;
pub(crate) const SIFT_ROWLOCK_REL_ROW_CAP: u32 = 32768;
pub(crate) const SIFT_TOUCHED_ROW_BYTES: u64 = 24;
pub(crate) const SIFT_TOUCHED_CHUNK_ROWS: u64 = 512;

const SIFT_ESC_FLAG_ACTIVE: u8 = 1 << 0;
const SIFT_ESC_FLAG_PREPARED: u8 = 1 << 1;

const SIFT_LOCK_REL_KEY_BLKNO: u32 = 0xFFFF_D000;
const SIFT_LOCK_PART_KEY_BASE: u32 = 0xFFFF_D001;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_LOCK_PART_ESC_SLOTS;
const SIFT_LOCK_REL_BULK_BLKNO: u32 = 0xFFFF_E000;
const SIFT_LOCK_PART_ESC_BASE: u32 = 0xFFFF_E001;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_F2_SPLIT_LOCK_BLKNO;
pub(crate) const SIFT_F2_ROW_2PC_LOCK_BLKNO: u32 = 0xFFFF_F810;

use crate::abi::consts::ACCESS_SHARE_LOCK;
pub(crate) use crate::abi::consts::NO_LOCK;
pub(crate) const ROW_SHARE_LOCK: c_int = 2;
use crate::abi::consts::ACCESS_EXCLUSIVE_LOCK;
use crate::abi::consts::EXCLUSIVE_LOCK;
use crate::abi::consts::ROW_EXCLUSIVE_LOCK;
pub(crate) use crate::abi::consts::SHARE_LOCK;

pub use crate::tbc_rest_ffi::tbl_fast_intent::CEscModes as CSiftEscModes;

use sift_abi::ffi::CSiftPartEscEntry;

const _: () = assert!(core::mem::size_of::<CSiftPartEscEntry>() == 64);

#[derive(Copy, Clone, Debug)]
pub(crate) struct LocalLock {
    pub(crate) loc: RelFileLocator,
    pub(crate) part_id: u64,
    pub(crate) dbid: u32,
    pub(crate) relid: u32,
    pub(crate) tier1_rows: u32,
    pub(crate) retry_at: u32,
    pub(crate) n_esc_parts: u32,
    pub(crate) intent_mode: i8,
    pub(crate) esc_mode: i8,
    pub(crate) held_max: i8,
    pub(crate) fast_slot: i8,
    pub(crate) fast_mode: i8,
    pub(crate) coarse_counted: bool,
    pub(crate) split_pinned: bool,
    pub(crate) published: bool,
    pub(crate) prepared_marked: bool,
    pub(crate) prepared_probe: u8,
    pub(crate) probe_epoch: u32,
    pub(crate) esc_sub: u32,
}

#[derive(Copy, Clone, Debug)]
pub(crate) struct EscSubRecord {
    pub(crate) loc: RelFileLocator,
    pub(crate) part_id: u64,
    pub(crate) subxid: u32,
    pub(crate) prev_intent: i8,
    pub(crate) prev_esc: i8,
    pub(crate) prev_held_max: i8,
    pub(crate) prev_fast: i8,
    pub(crate) prev_esc_sub: u32,
    pub(crate) took_split_pin: bool,
}

#[derive(Debug)]
pub(crate) struct EscState {
    pub(crate) shm: *mut c_void,
    pub(crate) pglm: bool,
    pub(crate) locks: Vec<LocalLock>,
    pub(crate) lock_idx: HashMap<(RelFileLocator, u64), usize>,
    pub(crate) sublog: Vec<EscSubRecord>,
}

impl Default for EscState {
    fn default() -> Self {
        Self {
            shm: ptr::null_mut(),
            pglm: false,
            locks: Vec::new(),
            lock_idx: HashMap::new(),
            sublog: Vec::new(),
        }
    }
}

thread_local! {
    pub(crate) static ESC: RefCell<EscState> = RefCell::new(EscState::default());
}

#[derive(Copy, Clone, Eq, PartialEq)]
pub(crate) enum DirOp {
    Publish,
    Remove,
    Mode,
    Retag,
    Prepared,
}

pub(crate) struct DirArg {
    pub(crate) loc: RelFileLocator,
    pub(crate) part_id: u64,
    pub(crate) top: u32,
    pub(crate) cur: u32,
    pub(crate) subxid: u32,
    pub(crate) mode: c_int,
}

pub(crate) use crate::table::pg_leaf::lock::{
    esc_attach_shm as sift_r3_esc_attach_shm, esc_backend_cache_kb as sift_r3_esc_backend_cache_kb,
    esc_dir_lock as sift_r3_esc_dir_lock, esc_dir_n_ptr as sift_r3_esc_dir_n_ptr,
    esc_dir_overflow_inc_and_log as sift_r3_esc_dir_overflow_inc_and_log,
    esc_max_locks_per_xact as sift_r3_esc_max_locks_per_xact,
    esc_max_prepared as sift_r3_esc_max_prepared, esc_page_lock_try as sift_r3_esc_page_lock_try,
    esc_page_unlock as sift_r3_esc_page_unlock,
    esc_prepared_epoch_inc as sift_r3_esc_prepared_epoch_inc,
    esc_prepared_epoch_read as sift_r3_esc_prepared_epoch_read, esc_rel_ids as sift_r3_esc_rel_ids,
    esc_release_cb_try as sift_r3_esc_release_cb_try, esc_reset_txn_cx as sift_r3_esc_reset_txn_cx,
    esc_temp_file_limit as sift_r3_esc_temp_file_limit,
    esc_tmfd_set_xmax as sift_r3_esc_tmfd_set_xmax, esc_xact_wait_try as sift_r3_esc_xact_wait_try,
    lock_2pc_present as sift_lock_2pc_present, sift_rowlock_txn_cx,
};

unsafe extern "C" {
    pub(crate) fn GetCurrentTransactionNestLevel() -> c_int;
}

#[inline]
pub(crate) const fn intent_modes(mode: c_int) -> CSiftEscModes {
    match mode {
        0 => CSiftEscModes {
            row: ACCESS_SHARE_LOCK,
            key: NO_LOCK,
        },
        1 => CSiftEscModes {
            row: ROW_SHARE_LOCK,
            key: NO_LOCK,
        },
        2 => CSiftEscModes {
            row: ROW_EXCLUSIVE_LOCK,
            key: NO_LOCK,
        },
        _ => CSiftEscModes {
            row: ROW_EXCLUSIVE_LOCK,
            key: ROW_EXCLUSIVE_LOCK,
        },
    }
}

#[inline]
pub(crate) const fn coarse_modes(mode: c_int) -> CSiftEscModes {
    match mode {
        0 => CSiftEscModes {
            row: ACCESS_SHARE_LOCK,
            key: SHARE_LOCK,
        },
        1 => CSiftEscModes {
            row: SHARE_LOCK,
            key: NO_LOCK,
        },
        2 => CSiftEscModes {
            row: EXCLUSIVE_LOCK,
            key: NO_LOCK,
        },
        _ => CSiftEscModes {
            row: ACCESS_EXCLUSIVE_LOCK,
            key: NO_LOCK,
        },
    }
}

#[inline]
pub(crate) const fn block_of(part_id: u64) -> u32 {
    if part_id == SIFT_ESC_PART_ALL {
        SIFT_LOCK_REL_BULK_BLKNO
    } else {
        SIFT_LOCK_PART_ESC_BASE + ((part_id % SIFT_LOCK_PART_ESC_SLOTS) as u32)
    }
}

#[inline]
pub(crate) const fn key_block_of(part_id: u64) -> u32 {
    if part_id == SIFT_ESC_PART_ALL {
        SIFT_LOCK_REL_KEY_BLKNO
    } else {
        SIFT_LOCK_PART_KEY_BASE + ((part_id % SIFT_LOCK_PART_ESC_SLOTS) as u32)
    }
}

pub(crate) fn attach_shm_impl(create: bool) -> *mut c_void {
    ESC.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.shm.is_null() && !st.pglm {
            let mut pglm_out = false;
            // SAFETY: attaches/creates shared memory segment in C.
            let s = unsafe { sift_r3_esc_attach_shm(create, &mut pglm_out) };
            st.shm = s;
            if pglm_out {
                st.pglm = true;
            }
        }
        st.shm
    })
}

/// Attaches (creating if absent) the shared row-lock segment.
#[unsafe(no_mangle)]
pub extern "C" fn sift_lock_shm_attach() -> *mut c_void {
    attach_shm_impl(true)
}

/// Attaches the shared row-lock segment only if it already exists.
#[unsafe(no_mangle)]
pub extern "C" fn sift_lock_shm_find() -> *mut c_void {
    attach_shm_impl(false)
}

/// Returns the escalation directory stripe for `(loc, part_id)`.
///
/// # Safety
/// `loc` must be a valid `RelFileLocator *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_esc_stripe_of(loc: *const RelFileLocator, part_id: u64) -> u32 {
    // SAFETY: `loc` is a valid `RelFileLocator` (`sizeof == 12`).
    let h = unsafe { sift_host_hash_bytes(loc.cast(), core::mem::size_of::<RelFileLocator>()) };
    pg_hash_combine(h, (part_id ^ (part_id >> 32)) as u32) % SIFT_ESC_STRIPES
}

pub(crate) fn dir_apply(op: DirOp, a: &DirArg) -> bool {
    let shm = ESC.with(|c| c.borrow().shm);
    if shm.is_null() {
        return false;
    }
    // SAFETY: computes stripe, obtains directory slice and count pointer.
    unsafe {
        let si = sift_esc_stripe_of(&a.loc, a.part_id);
        let entries = sift_esc_entries(shm, si).cast::<CSiftPartEscEntry>();
        let n_ptr = sift_r3_esc_dir_n_ptr(shm, si);
        let cap = sift_esc_dir_cap(shm);
        let mut reaped = false;
        let mut e: *mut CSiftPartEscEntry;

        loop {
            e = ptr::null_mut();
            sift_r3_esc_dir_lock(shm, si, true);
            let n = *n_ptr;
            for i in 0..n {
                let cand = entries.add(i as usize);
                if (*cand).part_id == a.part_id
                    && (*cand).top_xid == a.top
                    && (*cand).locator.spc_oid == a.loc.spc_oid
                    && (*cand).locator.db_oid == a.loc.db_oid
                    && (*cand).locator.rel_number == a.loc.rel_number
                {
                    e = cand;
                    break;
                }
            }
            if op == DirOp::Publish && e.is_null() && n >= cap && !reaped {
                sift_r3_esc_dir_lock(shm, si, false);
                sift_esc_dir_reap(shm, si);
                reaped = true;
                continue;
            }
            break;
        }

        let mut ok = true;
        if op == DirOp::Publish && e.is_null() {
            ok = *n_ptr < cap;
            if ok {
                let idx = *n_ptr;
                *n_ptr = idx + 1;
                e = entries.add(idx as usize);
                *e = CSiftPartEscEntry {
                    locator: sift_abi::ffi::CRelFileLocator {
                        spc_oid: a.loc.spc_oid,
                        db_oid: a.loc.db_oid,
                        rel_number: a.loc.rel_number,
                    },
                    pad0: 0,
                    part_id: a.part_id,
                    top_xid: a.top,
                    sub_eff_xid: 0,
                    subxid: 0,
                    mode: 0,
                    flags: SIFT_ESC_FLAG_ACTIVE,
                    pad1: 0,
                    reserved: [0; 24],
                };
            }
        }
        ok = ok && !e.is_null();
        if ok && op == DirOp::Remove {
            *n_ptr -= 1;
            *e = *entries.add(*n_ptr as usize);
        } else if ok {
            if op == DirOp::Mode || op == DirOp::Publish {
                (*e).mode = a.mode as u8;
            }
            if op == DirOp::Publish {
                (*e).sub_eff_xid = a.cur;
            }
            if op == DirOp::Publish || op == DirOp::Retag {
                (*e).subxid = a.subxid;
            }
            if op == DirOp::Prepared {
                (*e).flags |= SIFT_ESC_FLAG_PREPARED;
            }
        }
        sift_r3_esc_dir_lock(shm, si, false);
        ok
    }
}

pub(crate) fn conflicting_xid(loc: &RelFileLocator, part_id: u64, want: CSiftEscModes) -> u32 {
    let shm = ESC.with(|c| c.borrow().shm);
    if shm.is_null() {
        return 0;
    }
    // SAFETY: queries escalation directory and fast intentions.
    unsafe { sift_esc_in_the_way(shm, loc, part_id, want) }
}

/// Finds a conflicting holder XID for `(loc, part_id, mode)`.
///
/// # Safety
/// `loc` must be a valid `RelFileLocator *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_esc_find_conflicting_xid(
    loc: *const RelFileLocator,
    part_id: u64,
    mode: c_int,
) -> u32 {
    // SAFETY: `loc` is valid.
    conflicting_xid(unsafe { &*loc }, part_id, intent_modes(mode))
}

/// Drops directory entries for relation `loc`.
///
/// # Safety
/// `loc` must be a valid `RelFileLocator *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_esc_drop_rel(loc: *const RelFileLocator) {
    let shm = ESC.with(|c| c.borrow().shm);
    // SAFETY: drops relation entries from escalation directory.
    unsafe { sift_esc_dir_drop(shm, loc, 0) };
}

/// Drops directory entries for database `db`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_esc_drop_db(db: u32) {
    let shm = ESC.with(|c| c.borrow().shm);
    // SAFETY: drops database entries from escalation directory.
    unsafe { sift_esc_dir_drop(shm, ptr::null(), db) };
}

pub(crate) fn ensure_lock(
    st: &mut EscState,
    loc: RelFileLocator,
    dbid: u32,
    relid: u32,
    part_id: u64,
) -> usize {
    if let Some(&idx) = st.lock_idx.get(&(loc, part_id)) {
        return idx;
    }
    if part_id != SIFT_ESC_PART_ALL {
        let _ = ensure_lock(st, loc, dbid, relid, SIFT_ESC_PART_ALL);
    }
    if st.locks.is_empty() {
        // SAFETY: lazily creates transaction-scoped PG memory context for row locks.
        unsafe {
            let _ = sift_rowlock_txn_cx();
        }
    }
    let idx = st.locks.len();
    st.locks.push(LocalLock {
        loc,
        part_id,
        dbid,
        relid,
        tier1_rows: 0,
        retry_at: 0,
        n_esc_parts: 0,
        intent_mode: -1,
        esc_mode: -1,
        held_max: -1,
        fast_slot: -1,
        fast_mode: -1,
        coarse_counted: false,
        split_pinned: false,
        published: false,
        prepared_marked: false,
        prepared_probe: 0,
        probe_epoch: 0,
        esc_sub: 0,
    });
    st.lock_idx.insert((loc, part_id), idx);
    idx
}

pub(crate) fn note_transition(st: &mut EscState, idx: usize) {
    // SAFETY: reads transaction nest level and current subxid.
    if unsafe { GetCurrentTransactionNestLevel() } <= 1 {
        return;
    }
    // SAFETY: reads current subxid.
    let sub = unsafe { GetCurrentSubTransactionId() };
    let l = st.locks[idx];
    if st
        .sublog
        .iter()
        .rev()
        .take_while(|r| r.subxid == sub)
        .any(|r| r.loc == l.loc && r.part_id == l.part_id)
    {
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

#[inline]
pub(crate) fn dir_arg_of(l: &LocalLock) -> DirArg {
    DirArg {
        loc: l.loc,
        part_id: l.part_id,
        // SAFETY: reads top xid if any.
        top: unsafe { GetTopTransactionIdIfAny() },
        cur: 0,
        // SAFETY: reads current subxid.
        subxid: unsafe { GetCurrentSubTransactionId() },
        mode: c_int::from(l.esc_mode.max(0)),
    }
}

/// Reports whether `loc` has escalated in the current transaction.
///
/// # Safety
/// `loc` must be a valid `RelFileLocator *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_esc_rel_is_escalated(loc: *const RelFileLocator) -> bool {
    // SAFETY: `loc` is valid.
    let locator = unsafe { *loc };
    ESC.with(|cell| {
        let st = cell.borrow();
        st.lock_idx
            .get(&(locator, SIFT_ESC_PART_ALL))
            .is_some_and(|&i| st.locks[i].esc_mode >= 0 || st.locks[i].n_esc_parts > 0)
    })
}

/// Notes acquisition of a tier-1 row lock on `(loc, part_id)`.
///
/// # Safety
/// `loc` must be a valid `RelFileLocator *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_esc_note_tier1_acquire(
    loc: *const RelFileLocator,
    part_id: u64,
    mode: c_int,
    new_row: bool,
) {
    // SAFETY: `loc` is valid.
    let locator = unsafe { *loc };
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

/// Notes release of `count` tier-1 row locks on `(loc, part_id)`.
///
/// # Safety
/// `loc` must be a valid `RelFileLocator *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_esc_note_tier1_release(
    loc: *const RelFileLocator,
    part_id: u64,
    count: u32,
) {
    // SAFETY: `loc` is valid.
    let locator = unsafe { *loc };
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

/// Reports whether a prepared transaction may hold row locks on `rel`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_esc_prepared_locks_possible(rel: *mut c_void) -> bool {
    // SAFETY: reads `max_prepared_xacts`.
    if sift_r3_esc_max_prepared() == 0 {
        return false;
    }
    let mut loc = RelFileLocator::default();
    let mut dbid = 0u32;
    let mut relid = 0u32;
    // SAFETY: reads `Relation` locator and lockRelId.
    unsafe { sift_r3_esc_rel_ids(rel, &mut loc, &mut dbid, &mut relid) };
    let shm = attach_shm_impl(true);
    let cur_epoch = if !shm.is_null() {
        // SAFETY: atomic read of `prepared_epoch`.
        unsafe { sift_r3_esc_prepared_epoch_read(shm) }
    } else {
        0
    };
    ESC.with(|cell| {
        let mut st = cell.borrow_mut();
        let ri = ensure_lock(&mut st, loc, dbid, relid, SIFT_ESC_PART_ALL);
        let need_probe = st.locks[ri].prepared_probe == 0
            || (st.locks[ri].prepared_probe == 1
                && !shm.is_null()
                && cur_epoch != st.locks[ri].probe_epoch);
        if need_probe {
            st.locks[ri].probe_epoch = cur_epoch;
            // SAFETY: checks lock manager for 2PC page lock marker.
            let present = unsafe { sift_lock_2pc_present(dbid, relid) };
            st.locks[ri].prepared_probe = if present { 2 } else { 1 };
        }
        st.locks[ri].prepared_probe == 2
    })
}

/// Returns lock-manager IDs for `loc` during PREPARE.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_esc_prepared_ids(
    loc: *const RelFileLocator,
    dbid: *mut u32,
    relid: *mut u32,
    first: *mut bool,
) -> bool {
    // SAFETY: `loc` is valid.
    let locator = unsafe { *loc };
    ESC.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(&ri) = st.lock_idx.get(&(locator, SIFT_ESC_PART_ALL)) else {
            return false;
        };
        let l = &mut st.locks[ri];
        // SAFETY: caller provides writable output pointers.
        unsafe {
            *dbid = l.dbid;
            *relid = l.relid;
            *first = !l.prepared_marked;
        }
        l.prepared_marked = true;
        true
    })
}

/// Subtransaction event handler for tier-2/3 escalation state.
#[unsafe(no_mangle)]
pub extern "C" fn sift_esc_subxact_event(event: c_int, mysubid: u32, parentsubid: u32) {
    if event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB {
        return;
    }
    let abort = event == SUBXACT_EVENT_ABORT_SUB;
    let shm = ESC.with(|c| c.borrow().shm);
    let mut dir_ops: Vec<(DirOp, DirArg)> = Vec::new();
    let mut fast_restores: Vec<(c_int, c_int)> = Vec::new();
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
                } else if r.prev_esc >= 0
                    && st.locks[li].esc_mode != r.prev_esc
                    && st.locks[li].published
                {
                    dir_ops.push((DirOp::Mode, a));
                }
                if st.locks[li].fast_mode != r.prev_fast {
                    fast_restores.push((
                        c_int::from(st.locks[li].fast_slot),
                        c_int::from(r.prev_fast),
                    ));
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
    if !shm.is_null() {
        for (loc, pid) in coarse_leaves {
            // SAFETY: decrements `coarse_active`.
            unsafe { sift_esc_coarse_leave(shm, &loc, pid) };
        }
        for (slot, prev) in fast_restores {
            // SAFETY: restores fast-intent slot.
            unsafe { sift_fast_intent_restore(shm, slot, prev) };
        }
    }
}
