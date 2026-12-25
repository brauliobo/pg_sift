//! Rust replacement for `maint_pg.c`:
//! OLTP pacer DSM telemetry (`"sift_pacer_2"`), PG backend activity visitor,
//! WAL rate / defer / starve / pause / worker-budget policy glue.

use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence};

use crate::core_runtime::pacer::{
    CPaceDecision, sift_pacer_delay_ms, sift_rs_pacer_apply_sample, sift_rs_pacer_cold_turn,
    sift_rs_pacer_db_slot_start, sift_rs_pacer_defer_log_due, sift_rs_pacer_feed_fg,
    sift_rs_pacer_rel_wal_boost_pct, sift_rs_pacer_should_yield, sift_rs_pacer_wal_rate_kbps,
    sift_rs_pacer_wal_rel_slot, sift_rs_pacer_worker_budget_bytes, sift_rs_pacer_yield_slot,
};
use crate::r3_core_ffi::worker::{sift_worker_paced, sift_worker_tier};
use crate::tbc_rest_ffi::maint_types::{SIFT_TIER_P0, SIFT_TIER_P1, SIFT_TIER_P2};

use super::pace_crash::sift_maint_sync_standby_lag;
use super::runtime::sift_maint_active_workers;
use super::{
    CBackendActivity, SIFT_MEM_MIN_MAINT_BYTES, SIFT_PACE_DEFERRED, SIFT_PACE_FULL,
    SIFT_PACE_MODERATE, SIFT_PACE_THROTTLED, SiftPmLeafArgs, fetch_shmem_ptrs, leaf_op, leaf_q,
    maint_opts, my_db_id, now_ts, pg_call, rel_id, sift_am_oid_is_derived,
};

const SAMPLE_US: i64 = 20_000;
const LOCK_YIELD_US: i64 = 2_000_000;
const LOCK_YIELD_SLOTS: usize = 64;
const PACER_DB_SLOTS: usize = 64;
const WAL_REL_SLOTS: usize = 64;
const WAL_REL_WINDOW_US: i64 = 10_000_000;
const DEFER_CAP_US: i64 = 120_000_000;
const FOREGROUND_EVERY: u32 = 64;
const FG_RECORD_EVERY_US: i64 = 50_000;
const FG_IDLE_US: i64 = 1_000_000;
const SIFT_TIERS: usize = 4;

#[repr(C, align(64))]
struct PacerFg {
    fg_lat_ewma_us: AtomicU64,
    fg_lat_base_us: AtomicU64,
    last_fg_ts: AtomicU64,
}

#[repr(C, align(64))]
struct PacerWorker {
    last_sample_ts: AtomicU64,
    defer_until: AtomicU64,
    deferred_since: AtomicU64,
    defer_logged_at: AtomicU64,
    starved_at: [AtomicU64; SIFT_TIERS],
    active_oltp: AtomicU32,
    pacer_mode: AtomicU32,
    share_pm: AtomicU32,
    eff_delay_ms: AtomicU32,
}

#[repr(C, align(64))]
struct PacerLockYield {
    lock: AtomicBool,
    db: AtomicU32,
    rel: AtomicU32,
    at: AtomicU64,
}

#[repr(C, align(64))]
struct PacerDbSlot {
    db: AtomicU32,
    fg: PacerFg,
    w: PacerWorker,
}

#[repr(C)]
struct PacerRelWrite {
    lock: AtomicBool,
    db: AtomicU32,
    rel: AtomicU32,
    bytes: AtomicU64,
    next: AtomicU64,
    window_start: AtomicU64,
}

#[repr(C, align(64))]
struct PacerTelemetry {
    fg: PacerFg,
    w: PacerWorker,
    dbs: [PacerDbSlot; PACER_DB_SLOTS],
    yield_slots: [PacerLockYield; LOCK_YIELD_SLOTS],
    rel_wal: [PacerRelWrite; WAL_REL_SLOTS],
}

/// Mirror of `SiftPacerSnapshot` (`src/core/maint/pacer.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPacerSnapshot {
    pub active_oltp: u32,
    pub mode: u32,
    pub delay_ms: c_int,
}

struct PacerLocal {
    tel: *mut PacerTelemetry,
    own: Option<Box<PacerTelemetry>>,
    queue_rel: u32,
    fg_recorded_at: i64,
    fg_recorded_db: u32,
    fg_scans: u32,
    worker_delay: c_int,
    worker_rate: c_int,
    worker_bucket_rel: u32,
    worker_bucket: *mut AtomicU64,
    ring_cached: bool,
}

thread_local! {
    static PACER_LOC: core::cell::RefCell<PacerLocal> = const {
        core::cell::RefCell::new(PacerLocal {
            tel: ptr::null_mut(),
            own: None,
            queue_rel: 0,
            fg_recorded_at: 0,
            fg_recorded_db: 0,
            fg_scans: 0,
            worker_delay: -1,
            worker_rate: -1,
            worker_bucket_rel: 0,
            worker_bucket: ptr::null_mut(),
            ring_cached: false,
        })
    };
}

fn spin_lock(l: &AtomicBool) {
    while l
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
}

fn spin_unlock(l: &AtomicBool) {
    l.store(false, Ordering::Release);
}

fn slot_counters_init(fg: &PacerFg, w: &PacerWorker) {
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
    w.pacer_mode.store(SIFT_PACE_FULL, Ordering::Relaxed);
    w.share_pm.store(0, Ordering::Relaxed);
    w.eff_delay_ms.store(0, Ordering::Relaxed);
}

fn telemetry_counters_init(t: &PacerTelemetry) {
    slot_counters_init(&t.fg, &t.w);
    for s in &t.dbs {
        s.db.store(0, Ordering::Relaxed);
        slot_counters_init(&s.fg, &s.w);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_pacer_tel_init_cb(raw: *mut c_void) {
    let aligned = ((raw as usize + 63) & !63) as *mut PacerTelemetry;
    // SAFETY: DSM allocation has `sizeof(PacerTelemetry) + 64` bytes.
    unsafe { ptr::write_bytes(aligned, 0, 1) };
    // SAFETY: freshly zeroed aligned `PacerTelemetry`.
    telemetry_counters_init(unsafe { &*aligned });
}

fn telemetry() -> &'static PacerTelemetry {
    let cached = PACER_LOC.with(|l| l.borrow().tel);
    if !cached.is_null() {
        // SAFETY: lives for process lifetime (either DSM or leaked/TLS Box).
        return unsafe { &*cached };
    }
    let mut ptr_out: *mut PacerTelemetry = ptr::null_mut();
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 0;
        a.p[1] = c"sift_pacer_2".as_ptr().cast_mut().cast();
        a.u[0] = (size_of::<PacerTelemetry>() + 64) as u64;
        a.u[1] = 0;
        leaf_op(3, &mut a)?;
        let raw = a.u[0] as usize;
        if raw != 0 {
            ptr_out = ((raw + 63) & !63) as *mut PacerTelemetry;
        }
        Ok(())
    });
    PACER_LOC.with(|l| {
        let mut loc = l.borrow_mut();
        if ptr_out.is_null() {
            // SAFETY: `PacerTelemetry` is valid when all-zeroed.
            let mut b: Box<PacerTelemetry> = Box::new(unsafe { core::mem::zeroed() });
            telemetry_counters_init(&b);
            ptr_out = (&raw mut *b);
            loc.own = Some(b);
        }
        loc.tel = ptr_out;
    });
    // SAFETY: `ptr_out` is pinned in DSM or TLS `Box` for the backend lifetime.
    unsafe { &*ptr_out }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_backends_visit(visit: *const c_void, arg: *mut c_void) -> c_int {
    if leaf_q(1, ptr::null(), ptr::null(), 19) == 0 {
        return 0;
    }
    let max_be = leaf_q(1, ptr::null(), ptr::null(), 21) as i64 as c_int;
    let mut n = 0 as c_int;
    pg_call(|| {
        for i in 0..max_be {
            let mut act = CBackendActivity::default();
            if leaf_q(3, i as usize as *const c_void, (&raw mut act).cast(), 9) != 0 {
                let mut a = SiftPmLeafArgs::default();
                a.i[0] = 1;
                a.p[0] = visit.cast_mut();
                a.p[1] = (&raw mut act).cast();
                a.p[2] = arg;
                leaf_op(3, &mut a)?;
                if a.u[0] != 0 {
                    n += 1;
                }
            }
        }
        Ok(())
    });
    n
}

fn count_backends_matching(mut pred: impl FnMut(&CBackendActivity) -> bool) -> c_int {
    if leaf_q(1, ptr::null(), ptr::null(), 19) == 0 {
        return 0;
    }
    let max_be = leaf_q(1, ptr::null(), ptr::null(), 21) as i64 as c_int;
    let mut n = 0 as c_int;
    for i in 0..max_be {
        let mut act = CBackendActivity::default();
        if leaf_q(3, i as usize as *const c_void, (&raw mut act).cast(), 9) != 0 && pred(&act) {
            n += 1;
        }
    }
    n
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_running_backends(db: u32) -> c_int {
    count_backends_matching(|s| s.btype == 1 && (db == 0 || s.db == db) && s.state == 1)
}

fn slot_activity(s: &PacerDbSlot) -> u64 {
    let mut ts =
        s.fg.last_fg_ts
            .load(Ordering::Relaxed)
            .max(s.w.last_sample_ts.load(Ordering::Relaxed));
    for st in &s.w.starved_at {
        ts = ts.max(st.load(Ordering::Relaxed));
    }
    ts
}

fn db_slot(t: &PacerTelemetry, db: u32, create: bool) -> Option<&PacerDbSlot> {
    let start = sift_rs_pacer_db_slot_start(db) as usize;
    let mut empty: Option<&PacerDbSlot> = None;
    let mut victim: Option<(&PacerDbSlot, u32, u64)> = None;
    for k in 0..PACER_DB_SLOTS {
        let s = &t.dbs[(start + k) % PACER_DB_SLOTS];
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
    for k in 0..PACER_DB_SLOTS {
        let s = &t.dbs[(start + k) % PACER_DB_SLOTS];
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

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_forget_db(db: u32) {
    if let Some(s) = db_slot(telemetry(), db, false) {
        slot_counters_init(&s.fg, &s.w);
        fence(Ordering::Release);
        s.db.store(0, Ordering::Release);
    }
}

fn slot_ptrs(t: &PacerTelemetry, db: u32, create: bool) -> Option<(&PacerFg, &PacerWorker)> {
    if db == 0 {
        return Some((&t.fg, &t.w));
    }
    match db_slot(t, db, create) {
        Some(s) => Some((&s.fg, &s.w)),
        None => create.then_some((&t.fg, &t.w)),
    }
}

fn current_for_db(t: &PacerTelemetry, db: u32, observer: bool) -> CPaceDecision {
    let now = now_ts();
    let Some((fg, w)) = slot_ptrs(t, db, true) else {
        return CPaceDecision {
            mode: SIFT_PACE_FULL,
            share_pm: 0,
        };
    };
    let last = w.last_sample_ts.load(Ordering::Relaxed);
    if leaf_q(1, ptr::null(), ptr::null(), 19) != 0
        && now - (last as i64) >= SAMPLE_US
        && w.last_sample_ts
            .compare_exchange(last, now as u64, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    {
        let since = now - SAMPLE_US;
        let running = count_backends_matching(|s| {
            s.btype == 1
                && (db == 0 || s.db == db)
                && (s.state == 1 || (s.activity_at != 0 && s.activity_at >= since))
        }) as u32;
        let cpus = leaf_q(3, ptr::null(), ptr::null(), 4) as i32;
        let base_delay = leaf_q(2, ptr::null(), ptr::null(), 2) as i64 as i32;
        // SAFETY: atomic fields match `u64`/`u32` layout.
        unsafe {
            sift_rs_pacer_apply_sample(
                (&raw const fg.fg_lat_ewma_us).cast_mut().cast(),
                (&raw const fg.fg_lat_base_us).cast(),
                (&raw const fg.last_fg_ts).cast(),
                (&raw const w.active_oltp).cast_mut().cast(),
                (&raw const w.pacer_mode).cast_mut().cast(),
                (&raw const w.share_pm).cast_mut().cast(),
                (&raw const w.eff_delay_ms).cast_mut().cast(),
                (&raw const w.deferred_since).cast_mut().cast(),
                (&raw const w.defer_until).cast_mut().cast(),
                running,
                observer,
                cpus,
                base_delay,
                now,
            );
        }
    }
    CPaceDecision {
        mode: w.pacer_mode.load(Ordering::Relaxed),
        share_pm: w.share_pm.load(Ordering::Relaxed) as c_int,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pacer_snapshot(out: *mut CPacerSnapshot) {
    let t = telemetry();
    let db = my_db_id();
    let Some((_, w)) = slot_ptrs(t, db, false) else {
        // SAFETY: `out` is writable.
        unsafe {
            *out = CPacerSnapshot {
                active_oltp: 0,
                mode: SIFT_PACE_FULL,
                delay_ms: 0,
            }
        };
        return;
    };
    let last = w.last_sample_ts.load(Ordering::Relaxed);
    if last != 0 && now_ts() - (last as i64) >= 2 * SAMPLE_US {
        let obs = leaf_q(1, ptr::null(), ptr::null(), 4) == 1;
        let _ = current_for_db(t, db, obs);
    }
    // SAFETY: `out` is writable.
    unsafe {
        *out = CPacerSnapshot {
            active_oltp: w.active_oltp.load(Ordering::Relaxed),
            mode: w.pacer_mode.load(Ordering::Relaxed),
            delay_ms: w.eff_delay_ms.load(Ordering::Relaxed) as c_int,
        };
    }
}

fn feed_foreground(db: u32, usecs: i64, now: i64) {
    let skip = PACER_LOC.with(|l| {
        let mut loc = l.borrow_mut();
        if db == loc.fg_recorded_db && now - loc.fg_recorded_at < FG_RECORD_EVERY_US {
            true
        } else {
            loc.fg_recorded_at = now;
            loc.fg_recorded_db = db;
            false
        }
    });
    if skip {
        return;
    }
    let t = telemetry();
    if let Some((fg, _)) = slot_ptrs(t, db, true) {
        // SAFETY: atomic pointers are valid.
        unsafe {
            sift_rs_pacer_feed_fg(
                (&raw const fg.fg_lat_ewma_us).cast_mut().cast(),
                (&raw const fg.fg_lat_base_us).cast_mut().cast(),
                (&raw const fg.last_fg_ts).cast_mut().cast(),
                usecs,
                now,
            );
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_record_foreground(usecs: i64) {
    feed_foreground(my_db_id(), usecs, now_ts());
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_note_foreground(usecs: i64) {
    let fire = PACER_LOC.with(|l| {
        let mut loc = l.borrow_mut();
        loc.fg_scans = loc.fg_scans.wrapping_add(1);
        loc.fg_scans.is_multiple_of(FOREGROUND_EVERY)
    });
    if fire {
        sift_pacer_record_foreground(usecs);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_note_lock_yield(rel: u32) {
    let t = telemetry();
    let db = my_db_id();
    let y = &t.yield_slots[sift_rs_pacer_yield_slot(db, rel) as usize];
    let now = now_ts() as u64;
    spin_lock(&y.lock);
    y.db.store(db, Ordering::Relaxed);
    y.rel.store(rel, Ordering::Relaxed);
    y.at.store(now, Ordering::Relaxed);
    spin_unlock(&y.lock);
}

fn relation_yielded(t: &PacerTelemetry, db: u32, rel: u32, now: i64) -> bool {
    if rel == 0 {
        return false;
    }
    let y = &t.yield_slots[sift_rs_pacer_yield_slot(db, rel) as usize];
    spin_lock(&y.lock);
    let recent = y.db.load(Ordering::Relaxed) == db
        && y.rel.load(Ordering::Relaxed) == rel
        && now - (y.at.load(Ordering::Relaxed) as i64) < LOCK_YIELD_US;
    spin_unlock(&y.lock);
    recent && sift_pacer_running_backends(db) > 0
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_queue_relation(rel: u32) {
    PACER_LOC.with(|l| l.borrow_mut().queue_rel = rel);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_note_rel_write(rel: u32, bytes: u64) {
    if rel == 0 || bytes == 0 {
        return;
    }
    let t = telemetry();
    let db = my_db_id();
    let rw = &t.rel_wal[sift_rs_pacer_wal_rel_slot(db, rel) as usize];
    let now = now_ts();
    spin_lock(&rw.lock);
    if rw.db.load(Ordering::Relaxed) != db
        || rw.rel.load(Ordering::Relaxed) != rel
        || now - (rw.window_start.load(Ordering::Relaxed) as i64) >= WAL_REL_WINDOW_US
    {
        rw.db.store(db, Ordering::Relaxed);
        rw.rel.store(rel, Ordering::Relaxed);
        rw.bytes.store(bytes, Ordering::Relaxed);
        rw.window_start.store(now as u64, Ordering::Relaxed);
    } else {
        rw.bytes.fetch_add(bytes, Ordering::Relaxed);
    }
    spin_unlock(&rw.lock);
}

fn rel_wal_boost_pct(t: &PacerTelemetry, rel: u32) -> i32 {
    if rel == 0 {
        return 100;
    }
    let db = my_db_id();
    let rw = &t.rel_wal[sift_rs_pacer_wal_rel_slot(db, rel) as usize];
    let now = now_ts();
    spin_lock(&rw.lock);
    let (bytes, elapsed) = if rw.db.load(Ordering::Relaxed) == db
        && rw.rel.load(Ordering::Relaxed) == rel
        && now - (rw.window_start.load(Ordering::Relaxed) as i64) < WAL_REL_WINDOW_US
    {
        (
            rw.bytes.load(Ordering::Relaxed),
            now - (rw.window_start.load(Ordering::Relaxed) as i64),
        )
    } else {
        (0, 0)
    };
    spin_unlock(&rw.lock);
    sift_rs_pacer_rel_wal_boost_pct(bytes, elapsed)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_note_starved(tier: u32, db: u32, now: i64) {
    let t = telemetry();
    let ti = (tier as usize).min(SIFT_TIERS - 1);
    t.w.starved_at[ti].store(now as u64, Ordering::Relaxed);
    if let Some((_, w)) = slot_ptrs(t, db, true) {
        w.starved_at[ti].store(now as u64, Ordering::Relaxed);
    }
}

fn clear_starved_slot(w: &PacerWorker, ti: usize, now: i64) {
    let old = w.starved_at[ti].load(Ordering::Relaxed);
    if old != 0 && (old as i64) <= now {
        let _ = w.starved_at[ti].compare_exchange(old, 0, Ordering::AcqRel, Ordering::Relaxed);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_clear_starved(tier: u32, db: u32, now: i64) {
    let t = telemetry();
    let ti = (tier as usize).min(SIFT_TIERS - 1);
    clear_starved_slot(&t.w, ti, now);
    if db != 0 {
        if let Some((_, w)) = slot_ptrs(t, db, false) {
            clear_starved_slot(w, ti, now);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_should_yield(tier: u32, db: u32, now: i64) -> bool {
    let t = telemetry();
    let Some((_, w)) = slot_ptrs(t, db, false) else {
        return false;
    };
    let nap = leaf_q(2, ptr::null(), ptr::null(), 1) as i64 as i32;
    // SAFETY: `w.starved_at` has `SIFT_TIERS` `u64`s.
    unsafe { sift_rs_pacer_should_yield(w.starved_at.as_ptr().cast(), tier, nap, now) }
}

fn pacer_cached_throttled(t: &PacerTelemetry, db: u32, now: i64) -> bool {
    let Some((_, w)) = slot_ptrs(t, db, false) else {
        return false;
    };
    let last = w.last_sample_ts.load(Ordering::Relaxed);
    last != 0
        && now - (last as i64) < FG_IDLE_US
        && w.pacer_mode.load(Ordering::Relaxed) >= SIFT_PACE_THROTTLED
}

fn cold_turn<'a>(t: &'a PacerTelemetry, db: u32, rel: u32, now: i64) -> (u8, &'a PacerWorker, u64) {
    let throttled = if leaf_q(1, ptr::null(), ptr::null(), 19) != 0 {
        current_for_db(t, db, false).mode >= SIFT_PACE_THROTTLED
    } else {
        pacer_cached_throttled(t, db, now)
    };
    let (_, w) = slot_ptrs(t, db, true).unwrap_or((&t.fg, &t.w));
    let mut pass = 0u64;
    // SAFETY: atomic fields match `u64`.
    let turn = unsafe {
        sift_rs_pacer_cold_turn(
            (&raw const w.deferred_since).cast_mut().cast(),
            (&raw const w.defer_until).cast_mut().cast(),
            relation_yielded(t, db, rel, now),
            throttled,
            now,
            &mut pass,
        )
    };
    (turn, w, pass)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_cold_ready(db: u32, tier: u32, rel: u32) -> bool {
    tier < SIFT_TIER_P2 || db == 0 || cold_turn(telemetry(), db, rel, now_ts()).0 != 2
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_defer_db(db: u32, tier: u32, rel: u32) -> bool {
    if tier < SIFT_TIER_P2 || db == 0 {
        return false;
    }
    let now = now_ts();
    let (turn, w, pass) = cold_turn(telemetry(), db, rel, now);
    if turn == 0 {
        return false;
    }
    if turn == 1
        && w.defer_until
            .compare_exchange(
                pass,
                (now + DEFER_CAP_US) as u64,
                Ordering::AcqRel,
                Ordering::Relaxed,
            )
            .is_ok()
    {
        return false;
    }
    w.pacer_mode.store(SIFT_PACE_DEFERRED, Ordering::Relaxed);
    // SAFETY: atomic fields match `u64`.
    let log_due = unsafe {
        sift_rs_pacer_defer_log_due(
            (&raw const w.deferred_since).cast(),
            (&raw const w.defer_logged_at).cast_mut().cast(),
            now,
        )
    };
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 9;
        a.i[1] = 5;
        a.u[0] = u64::from(log_due);
        a.u[1] = u64::from(w.active_oltp.load(Ordering::Relaxed));
        a.u[2] = u64::from(w.eff_delay_ms.load(Ordering::Relaxed));
        leaf_op(3, &mut a)
    });
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_defer(tier: u32, rel: u32) -> bool {
    sift_pacer_defer_db(my_db_id(), tier, rel)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_throttled(db: u32) -> bool {
    if db == 0 {
        return false;
    }
    let t = telemetry();
    if leaf_q(1, ptr::null(), ptr::null(), 19) == 0 {
        return pacer_cached_throttled(t, db, now_ts());
    }
    current_for_db(t, db, false).mode >= SIFT_PACE_THROTTLED
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pacer_wal_bucket(m: *mut c_void) -> *mut c_void {
    let wb = PACER_LOC.with(|l| l.borrow().worker_bucket);
    if !wb.is_null() {
        return wb.cast();
    }
    fetch_shmem_ptrs(m)[74]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pacer_rel_wal_bucket(m: *mut c_void, rel: u32) -> *mut c_void {
    if rel != 0 {
        let t = telemetry();
        let rw = &t.rel_wal[sift_rs_pacer_wal_rel_slot(my_db_id(), rel) as usize];
        return (&raw const rw.next).cast_mut().cast();
    }
    fetch_shmem_ptrs(m)[74]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pacer_get_worker_state(
    delay: *mut c_int,
    rate: *mut c_int,
    bucket_rel: *mut u32,
    qrel: *mut u32,
) {
    PACER_LOC.with(|l| {
        let loc = l.borrow();
        // SAFETY: caller provides writable out pointers.
        unsafe {
            *delay = loc.worker_delay;
            *rate = loc.worker_rate;
            *bucket_rel = loc.worker_bucket_rel;
            *qrel = loc.queue_rel;
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_set_worker_state(
    delay: c_int,
    rate: c_int,
    bucket_rel: u32,
    qrel: u32,
) {
    let wb = if bucket_rel != 0 {
        let t = telemetry();
        let rw = &t.rel_wal[sift_rs_pacer_wal_rel_slot(my_db_id(), bucket_rel) as usize];
        (&raw const rw.next).cast_mut()
    } else {
        ptr::null_mut()
    };
    PACER_LOC.with(|l| {
        let mut loc = l.borrow_mut();
        loc.worker_delay = delay;
        loc.worker_rate = rate;
        loc.worker_bucket_rel = bucket_rel;
        loc.worker_bucket = wb;
        loc.queue_rel = qrel;
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_worker_options(rel: *mut c_void) -> bool {
    // SAFETY: `maint_opts` returns valid options.
    let opts = unsafe { *maint_opts(rel) };
    let brel = if opts.wal_rate < 0 { 0 } else { rel_id(rel) };
    let qrel = PACER_LOC.with(|l| l.borrow().queue_rel);
    sift_pacer_set_worker_state(opts.delay, opts.wal_rate, brel, qrel);
    // SAFETY: checks derived AM for testing gate.
    if opts.enabled && unsafe { sift_am_oid_is_derived(leaf_q(2, rel, ptr::null(), 18) as u32) } {
        let wr = sift_pacer_wal_rate_kbps();
        pg_call(|| {
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 5;
            a.i[1] = i64::from(opts.delay);
            a.i[2] = i64::from(wr);
            a.p[0] = rel;
            a.u[0] = 1;
            leaf_op(2, &mut a)
        });
    }
    opts.enabled
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_reset_options() {
    PACER_LOC.with(|l| {
        let mut loc = l.borrow_mut();
        loc.worker_delay = -1;
        loc.worker_rate = -1;
        loc.worker_bucket_rel = 0;
        loc.worker_bucket = ptr::null_mut();
    });
}

fn worker_opt_and_qrel(is_rate: bool) -> (c_int, u32) {
    let (val, qrel) = PACER_LOC.with(|l| {
        let loc = l.borrow();
        (
            if is_rate {
                loc.worker_rate
            } else {
                loc.worker_delay
            },
            loc.queue_rel,
        )
    });
    let eff = if val < 0 {
        leaf_q(2, ptr::null(), ptr::null(), if is_rate { 3 } else { 2 }) as i64 as c_int
    } else {
        val
    };
    (eff, qrel)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_pause_ms(tier: u32, rel: u32) -> c_int {
    let (delay, qrel) = worker_opt_and_qrel(false);
    let t = telemetry();
    let db = my_db_id();
    let mut d = current_for_db(t, db, false);
    if d.mode < SIFT_PACE_THROTTLED
        && relation_yielded(t, db, if rel != 0 { rel } else { qrel }, now_ts())
    {
        d = CPaceDecision {
            mode: SIFT_PACE_THROTTLED,
            share_pm: 0,
        };
    }
    // SAFETY: `&d` is valid.
    let mut ms = unsafe { sift_pacer_delay_ms(&d, tier, delay) };
    if ms < 0 {
        // SAFETY: `&d` is valid.
        ms = unsafe { sift_pacer_delay_ms(&d, SIFT_TIER_P1, delay) };
    }
    ms.max(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_ring_open() {
    if PACER_LOC.with(|l| l.borrow().ring_cached) {
        return;
    }
    pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 7;
        leaf_op(3, &mut a)
    });
    PACER_LOC.with(|l| l.borrow_mut().ring_cached = true);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_wal_rate_kbps() -> c_int {
    let (rate, qrel) = worker_opt_and_qrel(true);
    let t = telemetry();
    let d = current_for_db(t, my_db_id(), false);
    let p0 = rate <= 0 && sift_worker_paced() && sift_worker_tier() as u32 == SIFT_TIER_P0;
    let boost = if p0 && d.mode == SIFT_PACE_MODERATE {
        rel_wal_boost_pct(t, qrel)
    } else {
        100
    };
    let mut lag = 0u64;
    // SAFETY: `&mut lag` is writable.
    let has_sync = unsafe { sift_maint_sync_standby_lag(&mut lag) };
    sift_rs_pacer_wal_rate_kbps(rate, d.mode, p0, boost, has_sync, lag)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_worker_budget_bytes(nparticipants: c_int, noperators: c_int) -> usize {
    let mut out = 0usize;
    pg_call(|| {
        let paced = sift_worker_paced();
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 2;
        a.i[1] = if paced { 1 } else { i64::from(nparticipants) };
        a.i[2] = if paced { 1 } else { i64::from(noperators) };
        leaf_op(3, &mut a)?;
        let raw = a.u[0] as usize;
        out = if !paced {
            raw
        } else {
            sift_rs_pacer_worker_budget_bytes(
                raw,
                sift_maint_active_workers(),
                nparticipants,
                noperators,
                SIFT_MEM_MIN_MAINT_BYTES,
            )
        };
        Ok(())
    });
    out
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pacer_test_state(ewma_us: *mut u64, base_us: *mut u64) {
    let t = telemetry();
    if let Some((fg, _)) = slot_ptrs(t, my_db_id(), false) {
        // SAFETY: out pointers are writable.
        unsafe {
            *ewma_us = fg.fg_lat_ewma_us.load(Ordering::Relaxed);
            *base_us = fg.fg_lat_base_us.load(Ordering::Relaxed);
        }
    } else {
        // SAFETY: out pointers are writable.
        unsafe {
            *ewma_us = 0;
            *base_us = 0;
        }
    }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_test_note_foreground(usecs: i64) {
    let fire = PACER_LOC.with(|l| {
        let mut loc = l.borrow_mut();
        loc.fg_scans = loc.fg_scans.wrapping_add(1);
        if loc.fg_scans.is_multiple_of(FOREGROUND_EVERY) {
            Some(now_ts().max(loc.fg_recorded_at + FG_RECORD_EVERY_US))
        } else {
            None
        }
    });
    if let Some(ts) = fire {
        feed_foreground(my_db_id(), usecs, ts);
    }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_pacer_test_reset() {
    let t = telemetry();
    telemetry_counters_init(t);
    for y in &t.yield_slots {
        spin_lock(&y.lock);
        y.rel.store(0, Ordering::Relaxed);
        spin_unlock(&y.lock);
    }
    PACER_LOC.with(|l| {
        let mut loc = l.borrow_mut();
        loc.fg_recorded_at = 0;
        loc.fg_recorded_db = 0;
        loc.fg_scans = 0;
    });
    let _ = Cell::new(0);
}
