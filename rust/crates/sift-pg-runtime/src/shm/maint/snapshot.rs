//! Live C-ABI cutover for `src/core/maint/snapshot.c` (deleted).

use core::ffi::{CStr, c_char};
use core::slice;
use core::sync::atomic::{Ordering, fence};
use sift_abi::pg::USECS_PER_SEC;

use crate::runtime::maint::sched::{CMaintLive, CMaintSlot, sift_maint_rel_bucket};
use sift_maint::types::{MAINT_SLOTS, MAX_WORKERS, PacerTier};
use sift_shm::{fmix64, fold64};

use crate::shm::maint::jobs::sift_maint_aged_score;
use crate::shm::maint::types::CMaintAdmission;
use crate::shm::maint::types::CMaintClaim;
use crate::shm::maint::types::CMaintFullView;
use crate::shm::maint::types::CMaintHost;
use crate::shm::maint::types::CMaintJobErr;
use crate::shm::maint::types::CMaintRecent;
use crate::shm::maint::types::CMaintRelState;
use crate::shm::maint::types::CMaintRow;
use crate::shm::maint::types::CMaintStatus;
use crate::shm::maint::types::SIFT_MAINT_COALESCED_SHARDS;
use crate::shm::maint::types::SIFT_MAINT_ERR_DETAIL_LEN;
use crate::shm::maint::types::SIFT_MAINT_JOB_ERRS;
use crate::shm::maint::types::SIFT_MAINT_OUTCOMES;
use crate::shm::maint::types::SIFT_MAINT_RECENT;
use crate::shm::maint::types::SIFT_MAINT_SNAP_TRIES;
use crate::shm::maint::types::SIFT_MK_DERIVED_REFRESH;
use crate::shm::maint::types::SIFT_MK_TAIL_SHRINK;
use crate::shm::maint::types::SIFT_PHASE_TRUNCATE;
use crate::shm::maint::types::SIFT_SKIP_DEBOUNCE;
use crate::shm::maint::types::SIFT_SKIP_ERROR;
use crate::shm::maint::types::SIFT_SKIP_N;
use crate::shm::maint::types::SIFT_SKIP_NONE;
use crate::shm::maint::types::SIFT_SKIP_PACER_OLTP;
use crate::shm::maint::types::SIFT_SKIP_PEER;
use crate::shm::maint::types::SIFT_SKIP_STANDBY_STREAM;
use crate::shm::maint::types::SIFT_SLOT_CLAIMED;
use crate::shm::maint::types::SIFT_SLOT_FREE;
use crate::shm::maint::types::SIFT_SLOT_QUEUED;
use crate::shm::maint::types::SIFT_TIER_P1;
use crate::shm::maint::types::SIFT_TIER_P3;
use crate::shm::maint::types::defer_starved;
use crate::shm::maint::types::fetch_full_view;
use crate::shm::maint::types::load_u32;
use crate::shm::maint::types::load_u64;
use crate::shm::maint::types::refresh_debounce;
use crate::shm::maint::types::sift_maint_admission;
use crate::shm::maint::types::sift_maint_admission_blocker;
use crate::shm::maint::types::sift_maint_begin;
use crate::shm::maint::types::sift_maint_end;
use crate::shm::maint::types::sift_maint_host_lock;
use crate::shm::maint::types::sift_maint_host_unlock;

const SKIP_NAMES: [&CStr; SIFT_SKIP_N as usize] = [
    c"none",
    c"lock_busy",
    c"pacer_oltp",
    c"unsettled_dv",
    c"error",
    c"db_connect_backoff",
    c"quarantined",
    c"prepared_xact",
    c"standby_stream",
    c"standby_lag",
    c"storage_backpressure",
    c"insufficient_reloc_space",
    c"snapshot_held",
    c"dep_quarantined",
    c"unsupported_cap",
    c"cap_reached",
    c"paused",
    c"budget_exhausted",
    c"already_clean",
    c"debounce",
    c"peer",
];

const OUTCOME_NAMES: [&CStr; SIFT_MAINT_OUTCOMES] = [
    c"done",
    c"more",
    c"busy",
    c"deferred",
    c"failed",
    c"gone",
    c"reaped",
];

const MET_SKIP: [u32; SIFT_MAINT_OUTCOMES] = [
    SIFT_SKIP_DEBOUNCE,
    SIFT_SKIP_DEBOUNCE,
    SIFT_SKIP_PEER,
    SIFT_SKIP_PACER_OLTP,
    SIFT_SKIP_ERROR,
    SIFT_SKIP_DEBOUNCE,
    SIFT_SKIP_ERROR,
];

/// # Safety
/// `m` must point to a valid `SiftMaintShmem`.
pub unsafe fn sift_maint_recent(
    m: *mut sift_abi::HostMaintTable,
    db: u32,
    rel: u32,
    kind: u32,
) -> *mut CMaintRecent {
    let i = (fmix64(fold64(
        (u64::from(db) << 32) | u64::from(rel),
        u64::from(kind),
    )) as usize)
        & (SIFT_MAINT_RECENT - 1);
    // SAFETY: `i < SIFT_MAINT_RECENT`.
    unsafe { fetch_full_view(m).recent.add(i) }
}

/// # Safety
/// `m` and `s` must be valid, with `s` inside `m->slot`.
pub(crate) unsafe fn sift_maint_debounce(
    m: *mut sift_abi::HostMaintTable,
    s: *const CMaintSlot,
    now: i64,
) -> i64 {
    // SAFETY: `s` lies inside `m->slot`.
    unsafe {
        let slot = &*s;
        let v = fetch_full_view(m);
        if u32::from(slot.kind) == SIFT_MK_DERIVED_REFRESH {
            let idx = s.offset_from(v.slot) as usize;
            return refresh_debounce((*v.part_key.add(idx)).refresh(), now);
        }
        if u32::from(slot.kind) != SIFT_MK_TAIL_SHRINK {
            return 0;
        }
        let r = &*sift_maint_recent(m, slot.db, slot.rel, u32::from(slot.kind));
        if r.skip != SIFT_SKIP_STANDBY_STREAM {
            return 0;
        }
        let until = r.at.wrapping_add(60 * USECS_PER_SEC);
        if r.db == slot.db && r.rel == slot.rel && r.kind == u32::from(slot.kind) && until > now {
            until
        } else {
            0
        }
    }
}

unsafe fn queued_blocker(
    m: *const sift_abi::HostMaintTable,
    v: &CMaintFullView,
    a: &CMaintAdmission,
    i: i32,
    until: &mut i64,
) -> u32 {
    // SAFETY: `i` is in `0..MAINT_SLOTS` and `m` is readable under lock or seqlock.
    unsafe {
        let iu = i as usize;
        let s = &*v.slot.add(iu);
        let why = sift_maint_admission_blocker(m, a, i);
        *until = if why == SIFT_SKIP_DEBOUNCE {
            s.not_before
        } else {
            0
        };
        if why != SIFT_SKIP_DEBOUNCE {
            return why;
        }
        if u32::from(s.last_skip) != SIFT_SKIP_NONE {
            return u32::from(s.last_skip);
        }
        let last = usize::from((*v.tally.add(iu)).last);
        MET_SKIP.get(last).copied().unwrap_or(SIFT_SKIP_DEBOUNCE)
    }
}

unsafe fn copy_slot(
    m: *const sift_abi::HostMaintTable,
    v: &CMaintFullView,
    a: &CMaintAdmission,
    i: usize,
    rows: *mut CMaintRow,
    st: &mut CMaintStatus,
    n: &mut usize,
) -> i32 {
    // SAFETY: `i < MAINT_SLOTS` and `rows` (if non-null) holds `MAINT_SLOTS` entries.
    unsafe {
        let s = &*v.slot.add(i);
        if *v.khash.add(i) == 0 || s.state == SIFT_SLOT_FREE {
            return 0;
        }
        if usize::from(s.tier) >= PacerTier::COUNT {
            return -1;
        }
        if !rows.is_null() {
            let mut until = 0i64;
            let blocker = if s.state == SIFT_SLOT_QUEUED {
                queued_blocker(m, v, a, i as i32, &mut until)
            } else {
                SIFT_SKIP_NONE
            };
            if *n >= MAINT_SLOTS {
                return -1;
            }
            let live = if s.state == SIFT_SLOT_CLAIMED {
                *v.live.add(usize::from(s.active_pos) % MAX_WORKERS)
            } else {
                CMaintLive::default()
            };
            let done = if s.state == SIFT_SLOT_CLAIMED {
                s.done.saturating_add(live.done)
            } else {
                s.done
            };
            let mut total = if s.state == SIFT_SLOT_CLAIMED && live.total > 0 {
                s.total.max(s.done.saturating_add(live.total))
            } else {
                s.total
            };
            let bytes_written = if s.state == SIFT_SLOT_CLAIMED {
                s.bytes_written.saturating_add(live.bytes_written)
            } else {
                s.bytes_written
            };
            if total > 0 {
                total = total.max(done);
            }
            let queued = s.state == SIFT_SLOT_QUEUED;
            *rows.add(*n) = CMaintRow {
                pid: s.pid,
                db: s.db,
                rel: s.rel,
                _pad0: 0,
                part_id: s.part_id,
                kind: u32::from(s.kind),
                tier: u32::from(s.tier),
                priority: if queued {
                    sift_maint_aged_score(s.score, u32::from(s.tier), s.enqueued_at, a.now)
                } else {
                    s.score
                },
                phase: u32::from(s.phase),
                done,
                total,
                bytes_written,
                live,
                started_at: if queued { s.enqueued_at } else { s.claimed_at },
                not_before: if queued { s.not_before } else { 0 },
                queued,
                _pad1: [0; 3],
                last_skip: u32::from(s.last_skip),
                last_sqlstate: s.last_sqlstate,
                blocker,
                blocked_until: until,
                first_due: *v.first_due.add(i),
                tally: *v.tally.add(i),
            };
            *n += 1;
        }
        if s.state == SIFT_SLOT_QUEUED {
            st.queued[usize::from(s.tier)] += 1;
        } else {
            st.claimed += 1;
        }
        0
    }
}

unsafe fn copy_rows(
    m: *mut sift_abi::HostMaintTable,
    v: &CMaintFullView,
    now: i64,
    rows: *mut CMaintRow,
    st: &mut CMaintStatus,
) -> i32 {
    // SAFETY: reads `m` under seqlock or lock.
    unsafe {
        let nq = *v.nqueued as usize;
        let nc = *v.nclaimed as usize;
        *st = CMaintStatus::default();
        if nq > MAINT_SLOTS || nc > MAINT_SLOTS || nc > MAX_WORKERS {
            return -1;
        }
        let mut a = core::mem::MaybeUninit::<CMaintAdmission>::zeroed();
        if !rows.is_null() {
            sift_maint_admission(m, now, a.as_mut_ptr());
        }
        let adm = a.assume_init();
        let mut n = 0usize;
        for at in 0..nq {
            let si = usize::from(*v.queued.add(at));
            if copy_slot(m, v, &adm, si, rows, st, &mut n) < 0 {
                return -1;
            }
        }
        for at in 0..nc {
            let si = usize::from(*v.claimed.add(at));
            if copy_slot(m, v, &adm, si, rows, st, &mut n) < 0 {
                return -1;
            }
        }
        if !rows.is_null() {
            let recents = slice::from_raw_parts(v.recent, SIFT_MAINT_RECENT);
            for r in recents {
                if n >= MAINT_SLOTS {
                    break;
                }
                if r.skip == SIFT_SKIP_STANDBY_STREAM {
                    *rows.add(n) = CMaintRow {
                        pid: 0,
                        db: r.db,
                        rel: r.rel,
                        _pad0: 0,
                        part_id: 0,
                        kind: r.kind,
                        tier: SIFT_TIER_P3,
                        priority: 0,
                        phase: u32::from(SIFT_PHASE_TRUNCATE),
                        done: 0,
                        total: 0,
                        bytes_written: 0,
                        live: CMaintLive::default(),
                        started_at: r.at,
                        not_before: 0,
                        queued: false,
                        _pad1: [0; 3],
                        last_skip: r.skip,
                        last_sqlstate: 0,
                        blocker: SIFT_SKIP_NONE,
                        blocked_until: 0,
                        first_due: 0,
                        tally: Default::default(),
                    };
                    n += 1;
                }
            }
        }
        st.stats = *v.stats;
        for i in 0..SIFT_MAINT_COALESCED_SHARDS {
            st.stats.coalesced = st
                .stats
                .coalesced
                .wrapping_add(load_u64(v.coalesced_shards[i]));
        }
        n as i32
    }
}

/// # Safety
/// `m`, `host`, `status`, and (if non-null) `rows` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_snapshot(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    rows: *mut CMaintRow,
    status: *mut CMaintStatus,
) -> i32 {
    // SAFETY: `m`, `host`, `status` are valid non-null pointers.
    unsafe {
        let now = (*host).now.map_or(0, |f| f());
        let v = fetch_full_view(m);
        let st = &mut *status;
        let mut n = -1i32;
        for _ in 0..SIFT_MAINT_SNAP_TRIES {
            let seq = load_u32(v.seq);
            if (seq & 1) != 0 {
                continue;
            }
            fence(Ordering::Acquire);
            let got = copy_rows(m, &v, now, rows, st);
            fence(Ordering::Acquire);
            if got >= 0 && load_u32(v.seq) == seq {
                n = got;
                break;
            }
        }
        if n < 0 {
            sift_maint_host_lock(m);
            n = copy_rows(m, &v, now, rows, st);
            sift_maint_host_unlock(m);
        }
        st.workers_active = load_u32(v.active_workers);
        st.workers_max = load_u32(v.max_workers);
        if rows.is_null() {
            return n;
        }
        let rs = slice::from_raw_parts_mut(rows, n.max(0) as usize);
        if let Some(defer_fn) = (*host).defer_cold {
            let mut db = 0u32;
            let mut waits = false;
            for r in rs.iter_mut() {
                if !r.queued
                    || r.blocker != SIFT_SKIP_NONE
                    || r.tier <= SIFT_TIER_P1
                    || defer_starved(r.first_due, now)
                {
                    continue;
                }
                if r.db != db {
                    db = r.db;
                    waits = defer_fn(db);
                }
                if waits {
                    r.blocker = SIFT_SKIP_PACER_OLTP;
                }
            }
        }
        rs.sort_by(|a, b| {
            a.queued
                .cmp(&b.queued)
                .then_with(|| b.priority.cmp(&a.priority))
                .then_with(|| a.rel.cmp(&b.rel))
        });
        n
    }
}

fn clear_job_err_locked(v: &CMaintFullView, db: u32, rel: u32, kind: u32) {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let errs = slice::from_raw_parts_mut(v.job_errs, SIFT_MAINT_JOB_ERRS);
        for je in errs.iter_mut() {
            if je.sqlstate != 0 && je.db == db && je.rel == rel && je.kind == kind as u8 {
                core::ptr::write_bytes(je as *mut CMaintJobErr, 0, 1);
            }
        }
    }
}

/// # Safety
/// `m` may be null or a valid `SiftMaintShmem`; `detail` may be null or a C string.
pub unsafe fn sift_maint_note_job_err(
    m: *mut sift_abi::HostMaintTable,
    db: u32,
    rel: u32,
    kind: u32,
    sqlstate: u32,
    detail: *const c_char,
) {
    if m.is_null() || sqlstate == 0 {
        return;
    }
    // SAFETY: acquires writer bracket on `m`.
    unsafe {
        let v = fetch_full_view(m);
        sift_maint_begin(m);
        let errs = slice::from_raw_parts_mut(v.job_errs, SIFT_MAINT_JOB_ERRS);
        let mut free_idx: Option<usize> = None;
        let mut idx: Option<usize> = None;
        for (i, je) in errs.iter().enumerate() {
            if je.sqlstate != 0 && je.db == db && je.rel == rel && je.kind == kind as u8 {
                idx = Some(i);
                break;
            }
            if free_idx.is_none() && je.sqlstate == 0 {
                free_idx = Some(i);
            }
        }
        let target = match idx {
            Some(i) => i,
            None => {
                let slot = free_idx.unwrap_or_else(|| {
                    ((*v.job_errs_next).fetch_add(1, Ordering::Relaxed) as usize)
                        & (SIFT_MAINT_JOB_ERRS - 1)
                });
                core::ptr::write_bytes(&mut errs[slot] as *mut CMaintJobErr, 0, 1);
                errs[slot].db = db;
                errs[slot].rel = rel;
                errs[slot].kind = kind as u8;
                slot
            }
        };
        errs[target].sqlstate = sqlstate;
        if errs[target].detail[0] == 0 && !detail.is_null() {
            let bytes = CStr::from_ptr(detail).to_bytes();
            if !bytes.is_empty() {
                let len = bytes.len().min(SIFT_MAINT_ERR_DETAIL_LEN - 1);
                errs[target].detail[..len].copy_from_slice(&bytes[..len]);
                errs[target].detail[len] = 0;
            }
        }
        sift_maint_end(m);
    }
}

/// # Safety
/// `m` may be null or a valid `SiftMaintShmem`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_clear_job_err(
    m: *mut sift_abi::HostMaintTable,
    db: u32,
    rel: u32,
    kind: u32,
) {
    if m.is_null() {
        return;
    }
    // SAFETY: acquires writer bracket on `m`.
    unsafe {
        let v = fetch_full_view(m);
        sift_maint_begin(m);
        clear_job_err_locked(&v, db, rel, kind);
        let mut i = *v.rel_head.add(sift_maint_rel_bucket(db, rel) as usize);
        while i >= 0 {
            let s = &mut *v.slot.add(i as usize);
            if s.db == db && s.rel == rel && s.kind == kind as u8 && s.state != SIFT_SLOT_FREE {
                s.last_sqlstate = 0;
                if u32::from(s.last_skip) == SIFT_SKIP_ERROR {
                    s.last_skip = SIFT_SKIP_NONE as u8;
                }
            }
            i = s.rel_next;
        }
        sift_maint_end(m);
    }
}

/// # Safety
/// `m` must point to a valid `SiftMaintShmem`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_rel_state(
    m: *mut sift_abi::HostMaintTable,
    db: u32,
    rel: u32,
) -> CMaintRelState {
    let mut st = CMaintRelState::default();
    let mut last = 0i64;
    let mut err_sqlstate = 0u32;
    // SAFETY: acquires lock on `m`.
    unsafe {
        let v = fetch_full_view(m);
        sift_maint_host_lock(m);
        let mut i = *v.rel_head.add(sift_maint_rel_bucket(db, rel) as usize);
        while i >= 0 {
            let s = &*v.slot.add(i as usize);
            if s.db == db && s.rel == rel && s.state != SIFT_SLOT_FREE {
                st.running |= s.state == SIFT_SLOT_CLAIMED;
                if s.state == SIFT_SLOT_QUEUED
                    && s.not_before > 0
                    && (st.next_retry == 0 || s.not_before < st.next_retry)
                {
                    st.next_retry = s.not_before;
                }
                if s.last_sqlstate != 0 {
                    err_sqlstate = s.last_sqlstate;
                }
                if u32::from(s.last_skip) != SIFT_SKIP_NONE && s.enqueued_at >= last {
                    last = s.enqueued_at;
                    st.last_skip = u32::from(s.last_skip);
                    st.last_sqlstate = s.last_sqlstate;
                }
            }
            i = s.rel_next;
        }
        let r = &*sift_maint_recent(m, db, rel, SIFT_MK_TAIL_SHRINK);
        if r.db == db
            && r.rel == rel
            && r.kind == SIFT_MK_TAIL_SHRINK
            && r.at >= last
            && r.skip != SIFT_SKIP_NONE
        {
            st.last_skip = r.skip;
        }
        if st.last_sqlstate == 0 {
            st.last_sqlstate = err_sqlstate;
        }
        let errs = slice::from_raw_parts(v.job_errs, SIFT_MAINT_JOB_ERRS);
        for je in errs {
            if je.sqlstate != 0 && je.db == db && je.rel == rel {
                if st.last_sqlstate == 0 {
                    st.last_sqlstate = je.sqlstate;
                }
                if st.err_detail[0] == 0 && je.detail[0] != 0 {
                    st.err_detail.copy_from_slice(&je.detail);
                }
                break;
            }
        }
        sift_maint_host_unlock(m);
    }
    st
}

pub fn sift_maint_skip_name(why: u32) -> *const c_char {
    SKIP_NAMES
        .get(why as usize)
        .map_or(c"unknown".as_ptr(), |s| s.as_ptr())
}

/// # Safety
/// `m` and `claim` must be valid.
pub unsafe fn sift_maint_note_skip(
    m: *mut sift_abi::HostMaintTable,
    claim: *const CMaintClaim,
    pid: i32,
    why: u32,
    sqlstate: u32,
) {
    // SAFETY: acquires writer bracket on `m`.
    unsafe {
        let c = &*claim;
        let v = fetch_full_view(m);
        sift_maint_begin(m);
        let s = &mut *v.slot.add(c.slot as usize);
        if s.state == SIFT_SLOT_CLAIMED && s.generation == c.generation && s.pid == pid {
            s.last_skip = why as u8;
            s.last_sqlstate = if why == SIFT_SKIP_NONE {
                0
            } else if sqlstate != 0 {
                sqlstate
            } else {
                s.last_sqlstate
            };
            if why == SIFT_SKIP_NONE {
                clear_job_err_locked(&v, s.db, s.rel, u32::from(s.kind));
            }
        }
        sift_maint_end(m);
    }
}

/// # Safety
/// `m` and `claim` must be valid.
pub unsafe fn sift_maint_note_unsettled(
    m: *mut sift_abi::HostMaintTable,
    claim: *const CMaintClaim,
    pid: i32,
    horizon: u64,
) {
    // SAFETY: acquires writer bracket on `m`.
    unsafe {
        let c = &*claim;
        let v = fetch_full_view(m);
        sift_maint_begin(m);
        let s = &*v.slot.add(c.slot as usize);
        if s.state == SIFT_SLOT_CLAIMED && s.generation == c.generation && s.pid == pid {
            *v.unsettled_horizon.add(c.slot as usize) = horizon;
        }
        sift_maint_end(m);
    }
}

/// # Safety
/// `m`, `claim`, and `live` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_progress(
    m: *mut sift_abi::HostMaintTable,
    claim: *const CMaintClaim,
    phase: u32,
    done: u64,
    total: u64,
    bytes: u64,
    live: *const CMaintLive,
) {
    // SAFETY: acquires writer bracket on `m`.
    unsafe {
        let c = &*claim;
        let lvin = &*live;
        let v = fetch_full_view(m);
        sift_maint_begin(m);
        let s = &mut *v.slot.add(c.slot as usize);
        if s.state == SIFT_SLOT_CLAIMED && s.generation == c.generation {
            let lv = &mut *v.live.add(usize::from(s.active_pos) % MAX_WORKERS);
            s.phase = phase as u8;
            lv.done = lv.done.max(done);
            if total > 0 {
                lv.total = lv.total.max(total.max(lv.done));
            }
            lv.bytes_written = lv.bytes_written.max(bytes);
            lv.wal_bytes = lvin.wal_bytes;
            lv.object_bytes = lvin.object_bytes;
            lv.aux_workers = lvin.aux_workers;
        }
        sift_maint_end(m);
    }
}

pub fn sift_maint_outcome_name(outcome: i32) -> *const c_char {
    OUTCOME_NAMES
        .get(outcome as usize)
        .map_or(c"unknown".as_ptr(), |s| s.as_ptr())
}

/// # Safety
/// `m` must be locked exclusively and `0 <= i < MAINT_SLOTS`.
pub unsafe fn sift_maint_tally_end(
    m: *mut sift_abi::HostMaintTable,
    i: i32,
    outcome: i32,
    wal_bytes: u64,
) {
    // SAFETY: caller holds `m->lock` exclusively.
    unsafe {
        let v = fetch_full_view(m);
        let t = &mut *v.tally.add(i as usize);
        if (outcome as usize) < SIFT_MAINT_OUTCOMES {
            t.outcome[outcome as usize] += 1;
        }
        t.last = outcome as u8;
        t.wal_bytes = t.wal_bytes.saturating_add(wal_bytes);
    }
}
