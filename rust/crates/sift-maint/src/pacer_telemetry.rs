//! Pure-Rust atomic OLTP pacer shared telemetry structures and lock-free
//! per-database slot allocation (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence};

pub const PACER_DB_SLOTS_CAP: usize = 64;
pub const LOCK_YIELD_SLOTS_CAP: usize = 64;
pub const WAL_REL_SLOTS_CAP: usize = 64;
pub const SIFT_TIERS_COUNT: usize = 4;
pub const PACE_FULL_CODE: u32 = 0;

#[repr(C, align(64))]
#[derive(Debug, Default)]
pub struct PacerFg {
    pub fg_lat_ewma_us: AtomicU64,
    pub fg_lat_base_us: AtomicU64,
    pub last_fg_ts: AtomicU64,
}

#[repr(C, align(64))]
#[derive(Debug, Default)]
pub struct PacerWorker {
    pub last_sample_ts: AtomicU64,
    pub defer_until: AtomicU64,
    pub deferred_since: AtomicU64,
    pub defer_logged_at: AtomicU64,
    pub starved_at: [AtomicU64; SIFT_TIERS_COUNT],
    pub active_oltp: AtomicU32,
    pub pacer_mode: AtomicU32,
    pub share_pm: AtomicU32,
    pub eff_delay_ms: AtomicU32,
}

#[repr(C, align(64))]
#[derive(Debug, Default)]
pub struct PacerLockYield {
    pub lock: AtomicBool,
    pub db: AtomicU32,
    pub rel: AtomicU32,
    pub at: AtomicU64,
}

#[repr(C, align(64))]
#[derive(Debug, Default)]
pub struct PacerDbSlot {
    pub db: AtomicU32,
    pub fg: PacerFg,
    pub w: PacerWorker,
}

#[derive(Debug, Default)]
pub struct PacerRelWrite {
    pub lock: AtomicBool,
    pub db: AtomicU32,
    pub rel: AtomicU32,
    pub bytes: AtomicU64,
    pub next: AtomicU64,
    pub window_start: AtomicU64,
}

#[repr(C, align(64))]
#[derive(Debug)]
pub struct PacerTelemetry {
    pub fg: PacerFg,
    pub w: PacerWorker,
    pub dbs: [PacerDbSlot; PACER_DB_SLOTS_CAP],
    pub yield_slots: [PacerLockYield; LOCK_YIELD_SLOTS_CAP],
    pub rel_wal: [PacerRelWrite; WAL_REL_SLOTS_CAP],
}

impl Default for PacerTelemetry {
    fn default() -> Self {
        Self {
            fg: PacerFg::default(),
            w: PacerWorker::default(),
            dbs: core::array::from_fn(|_| PacerDbSlot::default()),
            yield_slots: core::array::from_fn(|_| PacerLockYield::default()),
            rel_wal: core::array::from_fn(|_| PacerRelWrite::default()),
        }
    }
}

/// Mirror of `SiftPacerSnapshot` (`src/core/runtime.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CPacerSnapshot {
    pub active_oltp: u32,
    pub mode: u32,
    pub delay_ms: c_int,
}

pub fn spin_lock(l: &AtomicBool) {
    while l
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
}

pub fn spin_unlock(l: &AtomicBool) {
    l.store(false, Ordering::Release);
}

pub fn slot_counters_init(fg: &PacerFg, w: &PacerWorker) {
    fg.fg_lat_ewma_us.store(0, Ordering::Relaxed);
    fg.fg_lat_base_us.store(0, Ordering::Relaxed);
    fg.last_fg_ts.store(0, Ordering::Relaxed);
    w.last_sample_ts.store(0, Ordering::Relaxed);
    w.defer_until.store(0, Ordering::Relaxed);
    w.deferred_since.store(0, Ordering::Relaxed);
    w.defer_logged_at.store(0, Ordering::Relaxed);
    for s in &w.starved_at {
        s.store(0, Ordering::Relaxed);
    }
    w.active_oltp.store(0, Ordering::Relaxed);
    w.pacer_mode.store(PACE_FULL_CODE, Ordering::Relaxed);
    w.share_pm.store(0, Ordering::Relaxed);
    w.eff_delay_ms.store(0, Ordering::Relaxed);
}

pub fn telemetry_counters_init(t: &PacerTelemetry) {
    slot_counters_init(&t.fg, &t.w);
    for s in &t.dbs {
        s.db.store(0, Ordering::Relaxed);
        slot_counters_init(&s.fg, &s.w);
    }
}

pub fn slot_activity(s: &PacerDbSlot) -> u64 {
    let mut ts =
        s.fg.last_fg_ts
            .load(Ordering::Relaxed)
            .max(s.w.last_sample_ts.load(Ordering::Relaxed));
    for st in &s.w.starved_at {
        ts = ts.max(st.load(Ordering::Relaxed));
    }
    ts
}

pub fn find_or_alloc_db_slot(
    t: &PacerTelemetry,
    db: u32,
    start: usize,
    create: bool,
) -> Option<&PacerDbSlot> {
    let mut empty: Option<&PacerDbSlot> = None;
    let mut victim: Option<(&PacerDbSlot, u32, u64)> = None;
    for k in 0..PACER_DB_SLOTS_CAP {
        let s = &t.dbs[(start + k) % PACER_DB_SLOTS_CAP];
        let cur = s.db.load(Ordering::Relaxed);
        if cur == db {
            return Some(s);
        }
        if empty.is_none() && cur == 0 {
            empty = Some(s);
        } else if create && cur != 0 {
            let ts = slot_activity(s);
            if victim.is_none_or(|(_, _, vt)| ts < vt) {
                victim = Some((s, cur, ts));
            }
        }
    }
    if !create {
        return None;
    }
    if let Some(e) = empty {
        match e
            .db
            .compare_exchange(0, db, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => return Some(e),
            Err(cur) if cur == db => return Some(e),
            Err(_) => {}
        }
    }
    for k in 0..PACER_DB_SLOTS_CAP {
        let s = &t.dbs[(start + k) % PACER_DB_SLOTS_CAP];
        let cur = s.db.load(Ordering::Relaxed);
        if cur == db {
            return Some(s);
        }
        if cur == 0 {
            match s
                .db
                .compare_exchange(0, db, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return Some(s),
                Err(v) if v == db => return Some(s),
                Err(_) => {}
            }
        }
    }
    if let Some((v, vdb, _)) = victim {
        if v.db
            .compare_exchange(vdb, db, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            slot_counters_init(&v.fg, &v.w);
            fence(Ordering::Release);
            return Some(v);
        }
    }
    None
}
