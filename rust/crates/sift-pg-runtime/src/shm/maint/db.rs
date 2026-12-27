//! Live C-ABI cutover for `src/core/maint/db.c` (deleted).

use core::slice;

use crate::runtime::maint::sched::{
    CMaintDbDir, CMaintDbState, CMaintRelHold, CMaintSlot, CMaintWorkerSlot, sift_maint_rel_bucket,
};
use sift_maint::types::{MAINT_SLOTS, MAX_WORKERS};

use crate::shm::maint::types::CMaintFullView;
use crate::shm::maint::types::CMaintHost;
use crate::shm::maint::types::DB_DIR_CAP;
use crate::shm::maint::types::DB_DIR_HASH;
use crate::shm::maint::types::DB_DIR_WORDS;
use crate::shm::maint::types::DBSTATE_CAP;
use crate::shm::maint::types::DBSTATE_HASH;
use crate::shm::maint::types::PICK_BEST;
use crate::shm::maint::types::REL_BUCKETS;
use crate::shm::maint::types::REL_HOLDS;
use crate::shm::maint::types::SIFT_MAINT_CONNECT_BACKOFF_MAX_US;
use crate::shm::maint::types::SIFT_MAINT_CONNECT_BACKOFF_US;
use crate::shm::maint::types::SIFT_MAINT_DEFER_US;
use crate::shm::maint::types::SIFT_MAINT_MODE_DYNAMIC;
use crate::shm::maint::types::SIFT_MAINT_MODE_LAUNCHER;
use crate::shm::maint::types::SIFT_MAINT_MODE_LOCAL;
use crate::shm::maint::types::SIFT_MAINT_MODE_OFF;
use crate::shm::maint::types::SIFT_MAINT_RECENT;
use crate::shm::maint::types::SIFT_MK_SLAB_FLUSH;
use crate::shm::maint::types::SIFT_SKIP_DB_CONNECT_BACKOFF;
use crate::shm::maint::types::SIFT_SKIP_NONE;
use crate::shm::maint::types::SIFT_SKIP_STANDBY_STREAM;
use crate::shm::maint::types::SIFT_SLOT_QUEUED;
use crate::shm::maint::types::db_state_blocks_ref;
use crate::shm::maint::types::fetch_full_view;
use crate::shm::maint::types::fmix32;
use crate::shm::maint::types::sift_maint_begin;
use crate::shm::maint::types::sift_maint_due_soon_idx;
use crate::shm::maint::types::sift_maint_end;
use crate::shm::maint::types::sift_maint_host_lock;
use crate::shm::maint::types::sift_maint_host_lock_shared;
use crate::shm::maint::types::sift_maint_host_unlock;
use crate::shm::maint::types::sift_maint_host_workers_limit;
use crate::shm::maint::types::sift_maint_pick;

fn dbs_hash_insert(v: &CMaintFullView, idx: i32, db: u32) {
    let mask = (DBSTATE_HASH - 1) as u32;
    let mut p = (fmix32(db) & mask) as usize;
    // SAFETY: caller holds `m->lock` exclusively and view pointers are valid.
    unsafe {
        let h = slice::from_raw_parts_mut(v.dbstate_hash, DBSTATE_HASH);
        while h[p] >= 0 {
            p = (p + 1) & (mask as usize);
        }
        h[p] = idx as i16;
        *v.dbstate_active += 1;
    }
}

fn dbs_hash_remove(v: &CMaintFullView, idx: i32, db: u32) {
    let mask = (DBSTATE_HASH - 1) as u32;
    let mut hole = (fmix32(db) & mask) as usize;
    // SAFETY: caller holds `m->lock` exclusively and view pointers are valid.
    unsafe {
        let h = slice::from_raw_parts_mut(v.dbstate_hash, DBSTATE_HASH);
        let dbs = slice::from_raw_parts(v.dbstate, DBSTATE_CAP);
        while i32::from(h[hole]) != idx {
            hole = (hole + 1) & (mask as usize);
        }
        hash_tombstone_shift(h, hole, mask, |e| dbs[e].db);
        *v.dbstate_active -= 1;
    }
}

fn hash_tombstone_shift(h: &mut [i16], mut hole: usize, mask: u32, key_of: impl Fn(usize) -> u32) {
    let m = mask as usize;
    let mut p = (hole + 1) & m;
    while h[p] >= 0 {
        let home = (fmix32(key_of(h[p] as usize)) & mask) as usize;
        if (p.wrapping_sub(home) & m) >= (p.wrapping_sub(hole) & m) {
            h[hole] = h[p];
            hole = p;
        }
        p = (p + 1) & m;
    }
    h[hole] = -1;
}

pub(crate) fn dbs_hash_find(v: &CMaintFullView, db: u32) -> i32 {
    // SAFETY: caller holds `m->lock` (shared or exclusive).
    unsafe {
        if *v.dbstate_active == 0 || db == 0 {
            return -1;
        }
        let mask = (DBSTATE_HASH - 1) as u32;
        let h = slice::from_raw_parts(v.dbstate_hash, DBSTATE_HASH);
        let dbs = slice::from_raw_parts(v.dbstate, DBSTATE_CAP);
        let mut p = (fmix32(db) & mask) as usize;
        while h[p] >= 0 {
            let idx = i32::from(h[p]);
            if dbs[idx as usize].db == db {
                return idx;
            }
            p = (p + 1) & (mask as usize);
        }
        -1
    }
}

fn entry_of(v: &CMaintFullView, db: u32) -> Option<usize> {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let idx = dbs_hash_find(v, db);
        if idx >= 0 {
            return Some(idx as usize);
        }
        let dbs = slice::from_raw_parts_mut(v.dbstate, DBSTATE_CAP);
        let mut spare_idx: Option<usize> = None;
        for (i, e) in dbs.iter().enumerate() {
            if e.db == 0 {
                spare_idx = Some(i);
                break;
            }
            let keep_e = e.rescan_needed || e.tail_deferred;
            let replace = match spare_idx {
                None => true,
                Some(si) => {
                    let sp = &dbs[si];
                    let keep_sp = sp.rescan_needed || sp.tail_deferred;
                    (keep_sp && !keep_e) || (keep_sp == keep_e && e.until < sp.until)
                }
            };
            if e.holds == 0 && replace {
                spare_idx = Some(i);
            }
        }
        if let Some(si) = spare_idx {
            let old_db = dbs[si].db;
            if old_db != 0 {
                dbs_hash_remove(v, si as i32, old_db);
            }
            dbs[si] = CMaintDbState {
                db,
                ..CMaintDbState::default()
            };
            dbs_hash_insert(v, si as i32, db);
        }
        spare_idx
    }
}

fn forget_backoff(v: &CMaintFullView, idx: usize) {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let e = &mut *v.dbstate.add(idx);
        e.backoff_us = 0;
        e.until = 0;
        if e.holds == 0 && !e.rescan_needed && !e.tail_deferred && e.db != 0 {
            let old_db = e.db;
            dbs_hash_remove(v, idx as i32, old_db);
            (*v.dbstate.add(idx)).db = 0;
        }
    }
}

fn note_backoff(v: &CMaintFullView, db: u32) {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let slots = slice::from_raw_parts_mut(v.slot, MAINT_SLOTS);
        if *v.db_dir_overflow == 0 {
            let d = db_dir_find_view(v, db);
            let mut i = if d >= 0 {
                (*v.db_dir.add(d as usize)).head
            } else {
                -1
            };
            while i >= 0 {
                let next = slots[i as usize].db_next;
                slots[i as usize].last_skip = SIFT_SKIP_DB_CONNECT_BACKOFF as u8;
                i = next;
            }
        } else {
            let nq = *v.nqueued as usize;
            let q = slice::from_raw_parts(v.queued, MAINT_SLOTS);
            for &si in &q[..nq] {
                let s = &mut slots[usize::from(si)];
                if s.db == db {
                    s.last_skip = SIFT_SKIP_DB_CONNECT_BACKOFF as u8;
                }
            }
        }
    }
}

fn clear_db_rescan(v: &CMaintFullView, db: u32, found: Option<&mut bool>) -> bool {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        if let Some(f) = found {
            *f = false;
            let idx = if db != 0 { dbs_hash_find(v, db) } else { -1 };
            if idx >= 0 {
                let e = &mut *v.dbstate.add(idx as usize);
                if e.rescan_needed {
                    e.rescan_needed = false;
                    if e.holds == 0 && e.backoff_us == 0 && !e.tail_deferred {
                        let old_db = e.db;
                        dbs_hash_remove(v, idx, old_db);
                        (*v.dbstate.add(idx as usize)).db = 0;
                    }
                    *f = true;
                }
            }
        } else {
            let idx = if db != 0 { dbs_hash_find(v, db) } else { -1 };
            if idx >= 0 {
                let e = &mut *v.dbstate.add(idx as usize);
                if e.rescan_needed {
                    e.rescan_needed = false;
                    if e.holds == 0 && e.backoff_us == 0 && !e.tail_deferred {
                        let old_db = e.db;
                        dbs_hash_remove(v, idx, old_db);
                        (*v.dbstate.add(idx as usize)).db = 0;
                    }
                }
            }
        }
        let mut any = false;
        if *v.dbstate_active > 0 {
            let dbs = slice::from_raw_parts_mut(v.dbstate, DBSTATE_CAP);
            for e in dbs.iter_mut() {
                if db == 0 && e.db != 0 && e.tail_deferred {
                    e.tail_deferred = false;
                    e.rescan_needed = true;
                }
                if e.rescan_needed {
                    any = true;
                    if db != 0 {
                        break;
                    }
                }
            }
        }
        any
    }
}

fn db_dir_slot_view(v: &CMaintFullView, db: u32) -> usize {
    let mask = (DB_DIR_HASH - 1) as u32;
    let mut p = (fmix32(db) & mask) as usize;
    // SAFETY: caller holds `m->lock` and view arrays are valid.
    unsafe {
        let h = slice::from_raw_parts(v.db_dir_hash, DB_DIR_HASH);
        let dirs = slice::from_raw_parts(v.db_dir, DB_DIR_CAP);
        for _ in 0..DB_DIR_HASH {
            let idx = h[p];
            if idx < 0 || dirs[idx as usize].db == db {
                return p;
            }
            p = (p + 1) & (mask as usize);
        }
    }
    0
}

pub(crate) fn db_dir_find_view(v: &CMaintFullView, db: u32) -> i32 {
    // SAFETY: caller holds `m->lock` and view arrays are valid.
    unsafe {
        let p = db_dir_slot_view(v, db);
        i32::from(*v.db_dir_hash.add(p))
    }
}

/// # Safety
/// `m` must point to a valid `SiftMaintShmem`.
pub unsafe fn sift_maint_db_connect_failed(m: *mut sift_abi::HostMaintTable, now: i64, db: u32) {
    // SAFETY: acquires exclusive writer bracket on `m`.
    unsafe {
        let v = fetch_full_view(m);
        sift_maint_begin(m);
        if let Some(idx) = entry_of(&v, db) {
            let e = &mut *v.dbstate.add(idx);
            e.backoff_us = if e.backoff_us == 0 {
                SIFT_MAINT_CONNECT_BACKOFF_US
            } else {
                e.backoff_us
                    .saturating_mul(2)
                    .min(SIFT_MAINT_CONNECT_BACKOFF_MAX_US)
            };
            e.until = now.wrapping_add(i64::from(e.backoff_us));
            note_backoff(&v, db);
        }
        sift_maint_end(m);
    }
}

/// # Safety
/// `m` must point to a valid `SiftMaintShmem`.
pub unsafe fn sift_maint_db_connected(m: *mut sift_abi::HostMaintTable, db: u32) {
    // SAFETY: acquires exclusive lock on `m`.
    unsafe {
        let v = fetch_full_view(m);
        sift_maint_host_lock(m);
        let idx = dbs_hash_find(&v, db);
        if idx >= 0 {
            forget_backoff(&v, idx as usize);
        }
        sift_maint_host_unlock(m);
    }
}

/// # Safety
/// `m` must point to a valid `SiftMaintShmem`.
pub unsafe fn sift_maint_db_hold(m: *mut sift_abi::HostMaintTable, db: u32) -> bool {
    // SAFETY: acquires exclusive lock on `m`.
    unsafe {
        let v = fetch_full_view(m);
        sift_maint_host_lock(m);
        let entry = entry_of(&v, db);
        if let Some(idx) = entry {
            (*v.dbstate.add(idx)).holds += 1;
        }
        sift_maint_host_unlock(m);
        entry.is_some()
    }
}

/// # Safety
/// `m` must point to a valid `SiftMaintShmem`.
pub unsafe fn sift_maint_db_release(m: *mut sift_abi::HostMaintTable, db: u32) {
    // SAFETY: acquires exclusive lock on `m`.
    unsafe {
        let v = fetch_full_view(m);
        sift_maint_host_lock(m);
        let idx = dbs_hash_find(&v, db);
        if idx >= 0 {
            let e = &mut *v.dbstate.add(idx as usize);
            if e.holds > 0 {
                e.holds -= 1;
                if e.holds == 0 {
                    forget_backoff(&v, idx as usize);
                }
            }
        }
        sift_maint_host_unlock(m);
    }
}

/// # Safety
/// `m` and `host` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_rel_hold(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    db: u32,
    rel: u32,
    procno: i32,
) -> bool {
    if db == 0 || rel == 0 {
        return false;
    }
    // SAFETY: `host->self_pid` is non-throwing; `m` is valid.
    unsafe {
        let pid = (*host).self_pid.map_or(0, |f| f());
        let v = fetch_full_view(m);
        sift_maint_begin(m);
        let holds = slice::from_raw_parts_mut(v.rel_holds, REL_HOLDS);
        let mut free_idx: Option<usize> = None;
        for (i, h) in holds.iter_mut().enumerate() {
            if h.count > 0 && h.db == db && h.rel == rel && h.pid == pid {
                h.count += 1;
                h.procno = procno;
                sift_maint_end(m);
                return true;
            }
            if h.count == 0 && free_idx.is_none() {
                free_idx = Some(i);
            }
        }
        let ok = if let Some(fi) = free_idx {
            if (*v.rel_holds_active as usize) < REL_HOLDS {
                holds[fi] = CMaintRelHold {
                    db,
                    rel,
                    pid,
                    procno,
                    count: 1,
                    pad: 0,
                };
                *v.rel_holds_active += 1;
                true
            } else {
                false
            }
        } else {
            false
        };
        sift_maint_end(m);
        ok
    }
}

/// # Safety
/// `m` and `host` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_rel_release(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    db: u32,
    rel: u32,
) {
    // SAFETY: `host->self_pid` is non-throwing; `m` is valid.
    unsafe {
        let pid = (*host).self_pid.map_or(0, |f| f());
        let v = fetch_full_view(m);
        sift_maint_begin(m);
        let holds = slice::from_raw_parts_mut(v.rel_holds, REL_HOLDS);
        for h in holds.iter_mut() {
            if h.count > 0 && h.db == db && h.rel == rel && h.pid == pid {
                h.count -= 1;
                if h.count == 0 {
                    *h = CMaintRelHold::default();
                    *v.rel_holds_active -= 1;
                }
                break;
            }
        }
        sift_maint_end(m);
    }
}

/// # Safety
/// `m` must point to a valid `SiftMaintShmem`.
pub unsafe fn sift_maint_rel_held(m: *const sift_abi::HostMaintTable, db: u32, rel: u32) -> bool {
    // SAFETY: caller holds lock or seqlock on `m`.
    unsafe {
        let v = fetch_full_view(m.cast_mut());
        if *v.rel_holds_active == 0 {
            return false;
        }
        let holds = slice::from_raw_parts(v.rel_holds, REL_HOLDS);
        holds
            .iter()
            .any(|h| h.count > 0 && h.db == db && h.rel == rel)
    }
}

/// # Safety
/// `m` must point to a valid `SiftMaintShmem`.
pub unsafe fn sift_maint_rel_held_locked(
    m: *mut sift_abi::HostMaintTable,
    db: u32,
    rel: u32,
) -> bool {
    // SAFETY: acquires shared lock on `m`.
    unsafe {
        sift_maint_host_lock_shared(m);
        let held = sift_maint_rel_held(m, db, rel);
        sift_maint_host_unlock(m);
        held
    }
}

/// # Safety
/// `m` must point to a valid `SiftMaintShmem`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_rel_claimed(
    m: *mut sift_abi::HostMaintTable,
    db: u32,
    rel: u32,
) -> bool {
    // SAFETY: acquires shared lock on `m`.
    unsafe {
        let v = fetch_full_view(m);
        sift_maint_host_lock_shared(m);
        let nc = *v.nclaimed as usize;
        let claimed = slice::from_raw_parts(v.claimed, MAINT_SLOTS);
        let slots = slice::from_raw_parts(v.slot, MAINT_SLOTS);
        let found = claimed[..nc].iter().any(|&si| {
            let s = &slots[usize::from(si)];
            s.db == db && s.rel == rel
        });
        sift_maint_host_unlock(m);
        found
    }
}

/// # Safety
/// `m` must be locked and `procnos` must hold at least `SIFT_MAINT_REL_HOLDS` entries.
pub unsafe fn sift_maint_rel_hold_wakes(
    m: *const sift_abi::HostMaintTable,
    db: u32,
    rel: u32,
    procnos: *mut i32,
) -> i32 {
    // SAFETY: caller holds `m->lock` and provides valid `procnos` buffer.
    unsafe {
        let v = fetch_full_view(m.cast_mut());
        if *v.rel_holds_active == 0 {
            return 0;
        }
        let holds = slice::from_raw_parts(v.rel_holds, REL_HOLDS);
        let mut n = 0usize;
        for h in holds {
            if h.count > 0 && h.procno >= 0 && (rel == 0 || (h.db == db && h.rel == rel)) {
                *procnos.add(n) = h.procno;
                n += 1;
            }
        }
        n as i32
    }
}

/// # Safety
/// `m` must point to a valid locked `SiftMaintShmem`.
pub(crate) unsafe fn sift_maint_db_worker_count(
    m: *const sift_abi::HostMaintTable,
    db: u32,
) -> i32 {
    // SAFETY: caller holds `m->lock`.
    unsafe {
        let v = fetch_full_view(m.cast_mut());
        let workers = slice::from_raw_parts(v.worker, MAX_WORKERS);
        workers
            .iter()
            .filter(|w| w.state != 0 && w.db == db)
            .count() as i32
    }
}

/// # Safety
/// `m` must point to a valid `SiftMaintShmem`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_db_workers(m: *mut sift_abi::HostMaintTable, db: u32) -> i32 {
    // SAFETY: acquires exclusive lock on `m`.
    unsafe {
        sift_maint_host_lock(m);
        let n = sift_maint_db_worker_count(m, db);
        sift_maint_host_unlock(m);
        n
    }
}

/// # Safety
/// `m` must point to a valid locked `SiftMaintShmem`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_db_mark_rescan(m: *mut sift_abi::HostMaintTable, db: u32) {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let v = fetch_full_view(m);
        let e = entry_of(&v, db);
        *v.rescan_needed = true;
        if let Some(idx) = e {
            (*v.dbstate.add(idx)).rescan_needed = true;
        }
    }
}

/// # Safety
/// `m` must point to a valid locked `SiftMaintShmem`.
pub(crate) unsafe fn sift_maint_db_clear_rescan(m: *mut sift_abi::HostMaintTable, db: u32) {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let v = fetch_full_view(m);
        let mut found = false;
        *v.rescan_needed = clear_db_rescan(&v, db, Some(&mut found));
    }
}

/// # Safety
/// `m` must point to a valid `SiftMaintShmem`.
pub unsafe fn sift_maint_take_rescan(m: *mut sift_abi::HostMaintTable, db: u32) -> bool {
    // SAFETY: acquires writer bracket on `m`.
    unsafe {
        let v = fetch_full_view(m);
        if !*v.rescan_needed {
            return false;
        }
        let mut take = false;
        sift_maint_begin(m);
        if *v.rescan_needed
            && *v.nrefused == 0
            && (*v.nqueued + *v.nclaimed) < crate::shm::maint::types::SIFT_MAINT_COALESCE_OCCUPANCY
        {
            let mut found = false;
            let any = clear_db_rescan(&v, db, Some(&mut found));
            if found || !any {
                *v.rescan_needed = any;
                take = true;
            }
        }
        sift_maint_end(m);
        take
    }
}

/// # Safety
/// `m` must be null or point to a valid `SiftMaintShmem`.
pub unsafe fn sift_maint_db_mark_tail_deferred(m: *mut sift_abi::HostMaintTable, db: u32) -> bool {
    if m.is_null() || db == 0 {
        return false;
    }
    // SAFETY: acquires writer bracket on `m`.
    unsafe {
        let v = fetch_full_view(m);
        sift_maint_begin(m);
        let first = !*v.tail_deferred;
        let e = entry_of(&v, db);
        *v.tail_deferred = true;
        if let Some(idx) = e {
            (*v.dbstate.add(idx)).tail_deferred = true;
        }
        sift_maint_end(m);
        first
    }
}

/// # Safety
/// `m` must be null or point to a valid `SiftMaintShmem`.
pub unsafe fn sift_maint_db_promote_tail_deferred(m: *mut sift_abi::HostMaintTable) {
    if m.is_null() {
        return;
    }
    // SAFETY: acquires writer bracket on `m`.
    unsafe {
        let v = fetch_full_view(m);
        if !*v.tail_deferred {
            return;
        }
        sift_maint_begin(m);
        if *v.tail_deferred {
            *v.tail_deferred = false;
            *v.rescan_needed = clear_db_rescan(&v, 0, None);
            let recents = slice::from_raw_parts_mut(v.recent, SIFT_MAINT_RECENT);
            for r in recents.iter_mut() {
                if r.skip == SIFT_SKIP_STANDBY_STREAM {
                    r.skip = SIFT_SKIP_NONE;
                }
            }
        }
        sift_maint_end(m);
    }
}

/// # Safety
/// `m` must point to a valid locked `SiftMaintShmem`.
pub(crate) unsafe fn sift_maint_db_rescan_next(
    m: *const sift_abi::HostMaintTable,
    now: i64,
    skip: u32,
) -> u32 {
    // SAFETY: caller holds `m->lock`.
    unsafe {
        let v = fetch_full_view(m.cast_mut());
        if !*v.rescan_needed || *v.dbstate_active == 0 {
            return 0;
        }
        let dbs = slice::from_raw_parts(v.dbstate, DBSTATE_CAP);
        let workers: &[CMaintWorkerSlot] = slice::from_raw_parts(v.worker, MAX_WORKERS);
        for e in dbs {
            if e.rescan_needed && e.db != skip && !db_state_blocks_ref(e, now) {
                let has_worker = workers.iter().any(|w| w.state != 0 && w.db == e.db);
                if !has_worker {
                    return e.db;
                }
            }
        }
        0
    }
}

/// # Safety
/// `m` and `host` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_has_work(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    db: u32,
    allow_cold: bool,
) -> bool {
    // SAFETY: `host->now` is non-throwing; acquires lock on `m`.
    unsafe {
        let now = (*host).now.map_or(0, |f| f());
        sift_maint_host_lock(m);
        let found =
            sift_maint_pick(m, db, allow_cold, false, now, PICK_BEST, core::ptr::null()) >= 0;
        sift_maint_host_unlock(m);
        found
    }
}

/// # Safety
/// `m` and `host` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_due_soon(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    db: u32,
) -> bool {
    // SAFETY: `host->now` is non-throwing; acquires lock on `m`.
    unsafe {
        let horizon = (*host)
            .now
            .map_or(0, |f| f())
            .wrapping_add(SIFT_MAINT_DEFER_US);
        sift_maint_host_lock(m);
        let found = sift_maint_due_soon_idx(m, db, horizon);
        sift_maint_host_unlock(m);
        found
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_effective_max(
    configured: i32,
    max_worker_processes: i32,
    bgworkers_other: i32,
) -> i32 {
    // SAFETY: reads GUC/limit helper without throwing.
    let lim = sift_maint_host_workers_limit();
    let cap = configured.min(lim).min((max_worker_processes / 2).max(1));
    let reserve = if max_worker_processes <= 3 {
        1
    } else {
        (max_worker_processes / 4).max(2)
    };
    let avail = max_worker_processes - reserve - bgworkers_other;
    cap.min(MAX_WORKERS as i32).min(avail).max(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_mode(
    async_maintenance: bool,
    preloaded: bool,
    table_ok: bool,
    worker_limit: i32,
) -> u32 {
    if !async_maintenance || worker_limit <= 0 {
        return SIFT_MAINT_MODE_OFF;
    }
    if !table_ok {
        return SIFT_MAINT_MODE_LOCAL;
    }
    if preloaded {
        SIFT_MAINT_MODE_LAUNCHER
    } else {
        SIFT_MAINT_MODE_DYNAMIC
    }
}

/// # Safety
/// `m` must be null or point to a valid `SiftMaintShmem`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_rel_has_other(
    m: *mut sift_abi::HostMaintTable,
    db: u32,
    rel: u32,
    kind: u32,
    skip_part_id: u64,
) -> bool {
    if m.is_null() {
        return false;
    }
    let rb = sift_maint_rel_bucket(db, rel) as usize;
    // SAFETY: acquires lock on `m`.
    unsafe {
        let v = fetch_full_view(m);
        sift_maint_host_lock(m);
        let rel_head = slice::from_raw_parts(v.rel_head, REL_BUCKETS);
        let slots: &[CMaintSlot] = slice::from_raw_parts(v.slot, MAINT_SLOTS);
        let mut found = false;
        let mut i = rel_head[rb];
        while i >= 0 {
            let s = &slots[i as usize];
            if s.db == db
                && s.rel == rel
                && s.state == SIFT_SLOT_QUEUED
                && (u32::from(s.kind) == kind || u32::from(s.kind) == SIFT_MK_SLAB_FLUSH)
                && (skip_part_id == 0 || s.part_id != skip_part_id)
            {
                found = true;
                break;
            }
            i = s.rel_next;
        }
        if !found {
            let nc = *v.nclaimed as usize;
            let claimed = slice::from_raw_parts(v.claimed, MAINT_SLOTS);
            for &si in &claimed[..nc] {
                let s = &slots[usize::from(si)];
                if s.db == db
                    && s.rel == rel
                    && (u32::from(s.kind) == kind || u32::from(s.kind) == SIFT_MK_SLAB_FLUSH)
                    && s.part_id != skip_part_id
                {
                    found = true;
                    break;
                }
            }
        }
        sift_maint_host_unlock(m);
        found
    }
}

/// # Safety
/// `m` must point to a valid locked `SiftMaintShmem`.
pub unsafe fn sift_maint_db_dir_acquire(m: *mut sift_abi::HostMaintTable, db: u32) -> i32 {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let v = fetch_full_view(m);
        let p = db_dir_slot_view(&v, db);
        let h = slice::from_raw_parts_mut(v.db_dir_hash, DB_DIR_HASH);
        if h[p] >= 0 {
            return i32::from(h[p]);
        }
        let free = slice::from_raw_parts_mut(v.db_dir_free, DB_DIR_WORDS);
        let mut free_idx: i32 = -1;
        for (w, word) in free.iter_mut().enumerate() {
            if *word != 0 {
                let bit = word.trailing_zeros() as usize;
                free_idx = (w * 64 + bit) as i32;
                *word &= !(1u64 << bit);
                break;
            }
        }
        if free_idx < 0 {
            return -1;
        }
        *v.db_dir.add(free_idx as usize) = CMaintDbDir {
            db,
            count: 0,
            cold_count: 0,
            tier_count: [0; 4],
            head: -1,
        };
        h[p] = free_idx as i16;
        free_idx
    }
}

/// # Safety
/// `m` must point to a valid locked `SiftMaintShmem` and `idx` must be an active `db_dir` index.
pub unsafe fn sift_maint_db_dir_release(m: *mut sift_abi::HostMaintTable, idx: i32) {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let v = fetch_full_view(m);
        let mask = (DB_DIR_HASH - 1) as u32;
        let db = (*v.db_dir.add(idx as usize)).db;
        let hole = db_dir_slot_view(&v, db);
        let h = slice::from_raw_parts_mut(v.db_dir_hash, DB_DIR_HASH);
        let dirs = slice::from_raw_parts_mut(v.db_dir, DB_DIR_CAP);
        hash_tombstone_shift(h, hole, mask, |e| dirs[e].db);
        dirs[idx as usize] = CMaintDbDir {
            db: 0,
            count: 0,
            cold_count: 0,
            tier_count: [0; 4],
            head: -1,
        };
        let uidx = idx as usize;
        *v.db_dir_free.add(uidx / 64) |= 1u64 << (uidx % 64);
    }
}
