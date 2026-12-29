use crate::runtime::maint::sched::{CMaintLive, CMaintSlot, sift_maint_rel_bucket};
use crate::shm::maint::jobs::sift_maint_aged_score;
use crate::shm::maint::types::{
    CMaintAdmission, CMaintClaim, CMaintFullView, CMaintHost, CMaintJobErr, CMaintRecent,
    CMaintRelState, CMaintRow, CMaintStatus, SIFT_MAINT_COALESCED_SHARDS,
    SIFT_MAINT_ERR_DETAIL_LEN, SIFT_MAINT_JOB_ERRS, SIFT_MAINT_OUTCOMES, SIFT_MAINT_RECENT,
    SIFT_MAINT_SNAP_TRIES, SIFT_MK_DERIVED_REFRESH, SIFT_MK_TAIL_SHRINK, SIFT_PHASE_TRUNCATE,
    SIFT_SKIP_DEBOUNCE, SIFT_SKIP_ERROR, SIFT_SKIP_N, SIFT_SKIP_NONE, SIFT_SKIP_PACER_OLTP,
    SIFT_SKIP_PEER, SIFT_SKIP_STANDBY_STREAM, SIFT_SLOT_CLAIMED, SIFT_SLOT_FREE, SIFT_SLOT_QUEUED,
    SIFT_TIER_P1, SIFT_TIER_P3, defer_starved, fetch_full_view, load_u32, load_u64,
    refresh_debounce, sift_maint_admission, sift_maint_admission_blocker, sift_maint_begin,
    sift_maint_end, sift_maint_host_lock, sift_maint_host_unlock,
};
use core::ffi::{CStr, c_char};
use core::sync::atomic::{Ordering, fence};
use sift_abi::pg::USECS_PER_SEC;
use sift_maint::types::{MAINT_SLOTS, MAX_WORKERS, PacerTier};
use sift_pg_base::zero::FromZeros;
use sift_shm::{fmix64, fold64};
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
    unsafe { fetch_full_view(m).recent.add(i) }
}
pub(crate) unsafe fn sift_maint_debounce(
    m: *mut sift_abi::HostMaintTable,
    s: *const CMaintSlot,
    now: i64,
) -> i64 {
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
enum RowSink<'a> {
    None,
    Raw { ptr: *mut CMaintRow, len: usize },
    Vec(&'a mut Vec<CMaintRow>),
}
impl RowSink<'_> {
    fn is_collecting(&self) -> bool {
        !matches!(self, Self::None)
    }
    fn clear(&mut self) {
        match self {
            Self::None => {}
            Self::Raw { len, .. } => *len = 0,
            Self::Vec(v) => v.clear(),
        }
    }
    fn len(&self) -> usize {
        match self {
            Self::None => 0,
            Self::Raw { len, .. } => *len,
            Self::Vec(v) => v.len(),
        }
    }
    unsafe fn push(&mut self, row: CMaintRow) -> bool {
        match self {
            Self::None => true,
            Self::Raw { ptr, len } => {
                if *len >= MAINT_SLOTS {
                    return false;
                }
                unsafe { *ptr.add(*len) = row };
                *len += 1;
                true
            }
            Self::Vec(v) => {
                if v.len() >= MAINT_SLOTS {
                    return false;
                }
                v.push(row);
                true
            }
        }
    }
    unsafe fn as_mut_slice(&mut self) -> &mut [CMaintRow] {
        match self {
            Self::None => &mut [],
            Self::Raw { ptr, len } => unsafe { sift_pg_base::guard::opt_slice_mut(*ptr, *len) },
            Self::Vec(v) => v.as_mut_slice(),
        }
    }
}
unsafe fn copy_slot(
    m: *const sift_abi::HostMaintTable,
    v: &CMaintFullView,
    a: &CMaintAdmission,
    i: usize,
    sink: &mut RowSink<'_>,
    st: &mut CMaintStatus,
) -> i32 {
    unsafe {
        let s = &*v.slot.add(i);
        if *v.khash.add(i) == 0 || s.state == SIFT_SLOT_FREE {
            return 0;
        }
        if usize::from(s.tier) >= PacerTier::COUNT {
            return -1;
        }
        if sink.is_collecting() {
            let mut until = 0i64;
            let blocker = if s.state == SIFT_SLOT_QUEUED {
                queued_blocker(m, v, a, i as i32, &mut until)
            } else {
                SIFT_SKIP_NONE
            };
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
            if !sink.push(CMaintRow {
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
            }) {
                return -1;
            }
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
    sink: &mut RowSink<'_>,
    st: &mut CMaintStatus,
) -> i32 {
    unsafe {
        let (nq, nc) = (*v.nqueued as usize, *v.nclaimed as usize);
        *st = CMaintStatus::default();
        if nq > MAINT_SLOTS || nc > MAINT_SLOTS || nc > MAX_WORKERS {
            return -1;
        }
        let mut a: CMaintAdmission = FromZeros::new_zeroed();
        if sink.is_collecting() {
            sift_maint_admission(m, now, &raw mut a);
        }
        let adm = a;
        for at in 0..nq {
            let si = usize::from(*v.queued.add(at));
            if copy_slot(m, v, &adm, si, sink, st) < 0 {
                return -1;
            }
        }
        for at in 0..nc {
            let si = usize::from(*v.claimed.add(at));
            if copy_slot(m, v, &adm, si, sink, st) < 0 {
                return -1;
            }
        }
        if sink.is_collecting() {
            let recents = sift_pg_base::guard::opt_slice(v.recent, SIFT_MAINT_RECENT);
            for r in recents {
                if r.skip == SIFT_SKIP_STANDBY_STREAM
                    && !sink.push(CMaintRow {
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
                    })
                {
                    break;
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
        sink.len() as i32
    }
}
unsafe fn snapshot_into(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    sink: &mut RowSink<'_>,
    st: &mut CMaintStatus,
) -> i32 {
    unsafe {
        let now = (*host).now.map_or(0, |f| f());
        let v = fetch_full_view(m);
        let mut n = -1i32;
        for _ in 0..SIFT_MAINT_SNAP_TRIES {
            let seq = load_u32(v.seq);
            if (seq & 1) != 0 {
                continue;
            }
            fence(Ordering::Acquire);
            sink.clear();
            let got = copy_rows(m, &v, now, sink, st);
            fence(Ordering::Acquire);
            if got >= 0 && load_u32(v.seq) == seq {
                n = got;
                break;
            }
        }
        if n < 0 {
            sift_maint_host_lock(m);
            sink.clear();
            n = copy_rows(m, &v, now, sink, st);
            sift_maint_host_unlock(m);
        }
        st.workers_active = load_u32(v.active_workers);
        st.workers_max = load_u32(v.max_workers);
        if !sink.is_collecting() {
            return n;
        }
        let rs = sink.as_mut_slice();
        if let Some(defer_fn) = (*host).defer_cold {
            let (mut db, mut waits) = (0u32, false);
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
        sift_host::sort::sort_by(rs, &mut |a, b| {
            a.queued
                .cmp(&b.queued)
                .then_with(|| b.priority.cmp(&a.priority))
                .then_with(|| a.rel.cmp(&b.rel))
        });
        n
    }
}
pub unsafe fn sift_maint_snapshot_vec(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    rows: &mut Vec<CMaintRow>,
    status: &mut CMaintStatus,
) -> i32 {
    unsafe { snapshot_into(m, host, &mut RowSink::Vec(rows), status) }
}
pub unsafe extern "C" fn sift_maint_snapshot(
    m: *mut sift_abi::HostMaintTable,
    host: *const CMaintHost,
    rows: *mut CMaintRow,
    status: *mut CMaintStatus,
) -> i32 {
    let mut sink = if rows.is_null() {
        RowSink::None
    } else {
        RowSink::Raw { ptr: rows, len: 0 }
    };
    unsafe { snapshot_into(m, host, &mut sink, &mut *status) }
}
fn clear_job_err_locked(v: &CMaintFullView, db: u32, rel: u32, kind: u32) {
    unsafe {
        let errs = sift_pg_base::guard::opt_slice_mut(v.job_errs, SIFT_MAINT_JOB_ERRS);
        for je in errs.iter_mut() {
            if je.sqlstate != 0 && je.db == db && je.rel == rel && je.kind == kind as u8 {
                sift_pg_base::zero::zero_slice(je as *mut CMaintJobErr, 1);
            }
        }
    }
}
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
    unsafe {
        let v = fetch_full_view(m);
        sift_maint_begin(m);
        let errs = sift_pg_base::guard::opt_slice_mut(v.job_errs, SIFT_MAINT_JOB_ERRS);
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
                sift_pg_base::zero::zero_slice(&mut errs[slot] as *mut CMaintJobErr, 1);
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
pub unsafe extern "C" fn sift_maint_clear_job_err(
    m: *mut sift_abi::HostMaintTable,
    db: u32,
    rel: u32,
    kind: u32,
) {
    if m.is_null() {
        return;
    }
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
pub unsafe extern "C" fn sift_maint_rel_state(
    m: *mut sift_abi::HostMaintTable,
    db: u32,
    rel: u32,
) -> CMaintRelState {
    let mut st = CMaintRelState::default();
    let (mut last, mut err_sqlstate) = (0i64, 0u32);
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
        let errs = sift_pg_base::guard::opt_slice(v.job_errs, SIFT_MAINT_JOB_ERRS);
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
pub unsafe fn sift_maint_note_skip(
    m: *mut sift_abi::HostMaintTable,
    c: &CMaintClaim,
    pid: i32,
    why: u32,
    sqlstate: u32,
) {
    unsafe {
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
pub unsafe fn sift_maint_note_unsettled(
    m: *mut sift_abi::HostMaintTable,
    c: &CMaintClaim,
    pid: i32,
    horizon: u64,
) {
    unsafe {
        let v = fetch_full_view(m);
        sift_maint_begin(m);
        let s = &*v.slot.add(c.slot as usize);
        if s.state == SIFT_SLOT_CLAIMED && s.generation == c.generation && s.pid == pid {
            *v.unsettled_horizon.add(c.slot as usize) = horizon;
        }
        sift_maint_end(m);
    }
}
pub unsafe extern "C" fn sift_maint_progress(
    m: *mut sift_abi::HostMaintTable,
    claim: *const CMaintClaim,
    phase: u32,
    done: u64,
    total: u64,
    bytes: u64,
    live: *const CMaintLive,
) {
    unsafe {
        let (c, lvin) = (&*claim, &*live);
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
pub unsafe fn sift_maint_tally_end(
    m: *mut sift_abi::HostMaintTable,
    i: i32,
    outcome: i32,
    wal_bytes: u64,
) {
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
