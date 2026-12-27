//! Secondary scheduler picker queries & admission evaluator (`sched_pick.c`):
//! `has_due_p0`, `due_soon_idx`, `needs_worker`, `pick_derived_incr`, `admission`, `admission_blocker`.

use core::slice;

use sift_maint::sched::heaps::HeapKind;
use sift_maint::types::{MAINT_SLOTS, MaintKind, PacerTier, SkipReason};

use crate::sys::runtime::maint::pick::CAdmission;
use crate::sys::runtime::maint::pick::CDeferDbs;
use crate::sys::runtime::maint::pick::CLAIM_SLOTS;
use crate::sys::runtime::maint::pick::DB_SLOTS;
use crate::sys::runtime::maint::pick::HeapFrontier;
use crate::sys::runtime::maint::pick::db_dir_find_raw;
use crate::sys::runtime::maint::pick::db_held_raw;
use crate::sys::runtime::maint::pick::db_index;
use crate::sys::runtime::maint::pick::db_worker_count_raw;
use crate::sys::runtime::maint::pick::defer_starved;
use crate::sys::runtime::maint::pick::index_claims;
use crate::sys::runtime::maint::pick::index_databases;
use crate::sys::runtime::maint::pick::is_derived_incr;
use crate::sys::runtime::maint::pick::older;
use crate::sys::runtime::maint::pick::rel_held_raw;
use crate::sys::runtime::maint::pick::slot_free;
use crate::sys::runtime::maint::pick::slot_runnable;
use crate::sys::runtime::maint::pick::stepped;
use crate::sys::runtime::maint::sched::CMaintShmemView;
use crate::sys::runtime::maint::sched::CMaintSlot;

/// # Safety
/// `v` must be valid; caller holds `m->lock`.
pub unsafe fn sift_rs_maint_has_due_p0(v: &CMaintShmemView, db: u32, now: i64) -> bool {
    // SAFETY: caller holds `m->lock`.
    unsafe {
        let view = &*v;
        if *view.queued_tier == 0 {
            return false;
        }
        let slots = slice::from_raw_parts(view.slot, MAINT_SLOTS);
        let p0_due = |s: &CMaintSlot| -> bool {
            s.tier == PacerTier::P0 as u8
                && slot_runnable(s, db, true, now)
                && !rel_held_raw(view, s.db, s.rel)
                && !db_held_raw(view, s.db, now)
        };
        let mut ovf = false;
        let nhot = *view.nready_max as usize;
        if nhot > 0 && slots[*view.ready_max_hot as usize].tier == PacerTier::P0 as u8 {
            if db == 0 && *view.rel_holds_active == 0 && *view.dbstate_active == 0 {
                return true;
            }
            let h = slice::from_raw_parts(view.ready_max_hot, nhot);
            let mut f = HeapFrontier::new(slots, h, HeapKind::ReadyMax);
            while let Some(i) = f.pop() {
                if slots[i].tier != PacerTier::P0 as u8 {
                    break;
                }
                if p0_due(&slots[i]) {
                    return true;
                }
            }
            ovf |= f.overflowed;
        }
        let ndelay = *view.ndelay as usize;
        if ndelay > 0 && slots[*view.delay_heap as usize].not_before <= now {
            let dh = slice::from_raw_parts(view.delay_heap, ndelay);
            let mut f = HeapFrontier::new(slots, dh, HeapKind::Delay);
            while let Some(i) = f.pop() {
                if slots[i].not_before > now {
                    break;
                }
                if p0_due(&slots[i]) {
                    return true;
                }
            }
            ovf |= f.overflowed;
        }
        if ovf {
            let nq = (*view.nqueued as usize).min(MAINT_SLOTS);
            for &s_u16 in slice::from_raw_parts(view.queued, nq) {
                if p0_due(&slots[usize::from(s_u16)]) {
                    return true;
                }
            }
        }
        false
    }
}

/// # Safety
/// `v` must be valid; caller holds `m->lock`.
pub unsafe fn sift_rs_maint_due_soon_idx(v: &CMaintShmemView, db: u32, horizon: i64) -> bool {
    // SAFETY: caller holds `m->lock`.
    unsafe {
        let view = &*v;
        if *view.nqueued == 0 {
            return false;
        }
        let d = if db != 0 && *view.db_dir_overflow == 0 {
            let idx = db_dir_find_raw(view, db);
            if idx < 0 {
                return false;
            }
            idx
        } else {
            -1
        };
        let mut derived_avail = 0i32;
        let _ = index_claims(view, None, &mut derived_avail);
        if derived_avail > 0
            && *view.rel_holds_active == 0
            && (db == 0 || (d >= 0 && (*view.db_dir.add(d as usize)).count == *view.nqueued))
        {
            let ready = *view.nready_max + *view.nready_max.add(1);
            if ready > 0 {
                return true;
            }
            return *view.ndelay > 0
                && (*view.slot.add(*view.delay_heap as usize)).not_before <= horizon;
        }
        let slots = slice::from_raw_parts(view.slot, MAINT_SLOTS);
        let check = |i: usize| -> bool {
            let s = &slots[i];
            (s.kind != MaintKind::DerivedRefresh as u8 || derived_avail > 0)
                && slot_runnable(s, db, true, horizon)
                && !rel_held_raw(view, s.db, s.rel)
        };
        if d >= 0 {
            let mut cur = (*view.db_dir.add(d as usize)).head;
            while cur >= 0 {
                if check(cur as usize) {
                    return true;
                }
                cur = slots[cur as usize].db_next;
            }
        } else {
            let nq = (*view.nqueued as usize).min(MAINT_SLOTS);
            for &s_u16 in slice::from_raw_parts(view.queued, nq) {
                if check(usize::from(s_u16)) {
                    return true;
                }
            }
        }
        false
    }
}

/// # Safety
/// `v` must be valid; caller holds `m->lock`.
pub unsafe fn sift_rs_maint_needs_worker(
    v: &CMaintShmemView,
    db: u32,
    allow_cold: bool,
    now: i64,
) -> bool {
    // SAFETY: caller holds `m->lock`.
    unsafe {
        let view = &*v;
        if db_held_raw(view, db, now) {
            return false;
        }
        let d = if db != 0 && *view.db_dir_overflow == 0 {
            let idx = db_dir_find_raw(view, db);
            if idx < 0 {
                return false;
            }
            let dir = &*view.db_dir.add(idx as usize);
            if !allow_cold && dir.count == dir.cold_count {
                return false;
            }
            idx
        } else {
            -1
        };
        let mut workers = db_worker_count_raw(view, db);
        if !allow_cold && workers > 0 {
            return false;
        }
        let mut claims = [0u32; CLAIM_SLOTS];
        let mut derived_avail = 0i32;
        let mask = index_claims(view, Some(&mut claims), &mut derived_avail);
        let slots = slice::from_raw_parts(view.slot, MAINT_SLOTS);
        let nclaimed = (*view.nclaimed as usize).min(MAINT_SLOTS);
        for &c_u16 in slice::from_raw_parts(view.claimed, nclaimed) {
            if slots[usize::from(c_u16)].db == db {
                workers -= 1;
            }
        }
        let mut runnable = 0i32;
        let mut is_candidate = |i: usize| -> bool {
            slot_free(view, slots, &claims, mask, i, db, allow_cold, now)
                && (slots[i].kind != MaintKind::DerivedRefresh as u8 || {
                    let ok = derived_avail > 0;
                    derived_avail -= 1;
                    ok
                })
        };
        if d >= 0 {
            let mut cur = (*view.db_dir.add(d as usize)).head;
            while runnable <= workers && cur >= 0 {
                if is_candidate(cur as usize) {
                    runnable += 1;
                }
                cur = slots[cur as usize].db_next;
            }
        } else {
            let nq = (*view.nqueued as usize).min(MAINT_SLOTS);
            for &s_u16 in slice::from_raw_parts(view.queued, nq) {
                if runnable > workers {
                    break;
                }
                if is_candidate(usize::from(s_u16)) {
                    runnable += 1;
                }
            }
        }
        runnable > workers
    }
}

/// # Safety
/// `v` must be valid; `defer` may be null; caller holds `m->lock`.
pub unsafe fn sift_rs_maint_pick_derived_incr(
    v: &CMaintShmemView,
    now: i64,
    defer: *const CDeferDbs,
) -> i32 {
    // SAFETY: caller holds `m->lock`.
    unsafe {
        let view = &*v;
        if *view.nqueued == 0 || view.max_derived_workers <= 0 {
            return -1;
        }
        let mut claims = [0u32; CLAIM_SLOTS];
        let mut derived_avail = 0i32;
        let mask = index_claims(view, Some(&mut claims), &mut derived_avail);
        if derived_avail <= 0 {
            return -1;
        }
        let mut dbs = [0u32; DB_SLOTS];
        index_databases(view, &mut dbs, now);
        let slots = slice::from_raw_parts(view.slot, MAINT_SLOTS);
        let first_due = slice::from_raw_parts(view.first_due, MAINT_SLOTS);
        let defer_ref = defer.as_ref();
        let nq = (*view.nqueued as usize).min(MAINT_SLOTS);
        let mut unserved = -1i32;
        let mut served = -1i32;

        for &s_u16 in slice::from_raw_parts(view.queued, nq) {
            let i = usize::from(s_u16);
            let s = &slots[i];
            if !is_derived_incr(view, s) || !slot_free(view, slots, &claims, mask, i, 0, true, now)
            {
                continue;
            }
            if let Some(def) = defer_ref
                && (s.db == def.skip || (!defer_starved(first_due[i], now) && def.has(s.db)))
            {
                continue;
            }
            if dbs[db_index(&dbs, s.db)] == 0 {
                if older(slots, i, unserved) {
                    unserved = i as i32;
                }
            } else if older(slots, i, served) {
                served = i as i32;
            }
        }
        if unserved >= 0 { unserved } else { served }
    }
}

/// # Safety
/// `v` and `a` must be valid; caller holds `m->lock`.
pub unsafe fn sift_rs_maint_admission(v: &CMaintShmemView, now: i64, a: *mut CAdmission) {
    if a.is_null() {
        return;
    }
    // SAFETY: caller holds `m->lock` and `a` is writable.
    unsafe {
        let adm = &mut *a;
        adm.now = now;
        adm.mask = index_claims(&*v, Some(&mut adm.claims), &mut adm.derived_avail);
    }
}

/// # Safety
/// `v` and `a` must be valid; `0 <= i < MAINT_SLOTS`; caller holds `m->lock`.
pub unsafe fn sift_rs_maint_admission_blocker(
    v: &CMaintShmemView,
    a: *const CAdmission,
    i: i32,
) -> u32 {
    if a.is_null() || i < 0 || (i as usize) >= MAINT_SLOTS {
        return SkipReason::None as u32;
    }
    // SAFETY: caller holds `m->lock`.
    unsafe {
        let view = &*v;
        let adm = &*a;
        let slots = slice::from_raw_parts(view.slot, MAINT_SLOTS);
        let s = &slots[i as usize];
        if s.not_before > adm.now {
            return SkipReason::Debounce as u32;
        }
        if rel_held_raw(view, s.db, s.rel) {
            return SkipReason::Paused as u32;
        }
        if stepped(slots, &adm.claims, adm.mask, s) {
            return SkipReason::Peer as u32;
        }
        if s.kind == MaintKind::DerivedRefresh as u8 && adm.derived_avail <= 0 {
            return SkipReason::CapReached as u32;
        }
        SkipReason::None as u32
    }
}
