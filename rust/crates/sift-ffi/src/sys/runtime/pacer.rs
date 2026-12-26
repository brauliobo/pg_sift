//! C-ABI FFI exports for the adaptive OLTP pacer (`src/core/maint/pacer.h` -> `sift-maint::pacer`).

use core::ffi::c_int;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_maint::pacer::{
    DEFER_CAP_US, FG_IDLE_US, FG_QUIET_US, LAT_FLOOR_US, PaceDecision, PaceLoad, PacerMode, decide,
    delay_ms, effective_cpu_slots,
};
use sift_maint::standby::STANDBY_SLOW_LAG;
use sift_maint::types::PacerTier;
use sift_shm::{fmix32, fmix64};

const DEFER_LOG_AFTER_US: i64 = 60 * 1_000_000;
const DEFER_LOG_EVERY_US: i64 = 10 * 60 * 1_000_000;
use crate::abi::consts::{LOCK_YIELD_SLOTS, PACER_DB_SLOTS, WAL_REL_SLOTS};

/// C-ABI mirror of `SiftPaceLoad` (`src/core/maint/pacer.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CPaceLoad {
    pub active_oltp: u32,
    pub cpu_slots: u32,
    pub lat_ewma_us: u64,
    pub lat_base_us: u64,
    pub lock_yields: u32,
}

/// C-ABI mirror of `SiftPaceDecision` (`src/core/maint/pacer.h`, 8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CPaceDecision {
    pub mode: u32,
    pub share_pm: c_int,
}

#[inline]
fn tier_from_u32(v: u32) -> PacerTier {
    match v {
        0 => PacerTier::P0,
        1 => PacerTier::P1,
        2 => PacerTier::P2,
        _ => PacerTier::P3,
    }
}

#[inline]
fn mode_from_u32(v: u32) -> PacerMode {
    match v {
        0 => PacerMode::Full,
        1 => PacerMode::Moderate,
        2 => PacerMode::Throttled,
        _ => PacerMode::Deferred,
    }
}

/// Direct C-ABI export of `sift_pacer_decide` backed by `sift_maint::pacer::decide`.
///
/// # Safety
/// `load` must point to a valid `SiftPaceLoad`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pacer_decide(load: *const CPaceLoad) -> CPaceDecision {
    if load.is_null() {
        return CPaceDecision {
            mode: PacerMode::Full as u32,
            share_pm: 0,
        };
    }
    // SAFETY: caller guarantees `load` is a valid `SiftPaceLoad` pointer.
    let l = unsafe { *load };
    let d = decide(PaceLoad {
        active_oltp: l.active_oltp,
        cpu_slots: l.cpu_slots,
        lat_ewma_us: l.lat_ewma_us,
        lat_base_us: l.lat_base_us,
        lock_yields: l.lock_yields,
    });
    CPaceDecision {
        mode: d.mode as u32,
        share_pm: d.share_pm,
    }
}

/// Direct C-ABI export of `sift_pacer_delay_ms` backed by `sift_maint::pacer::delay_ms`.
///
/// # Safety
/// `d` must point to a valid `SiftPaceDecision`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pacer_delay_ms(
    d: *const CPaceDecision,
    tier: u32,
    base_delay_ms: c_int,
) -> c_int {
    if d.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `d` is valid.
    let dec = unsafe { *d };
    let rs_dec = PaceDecision {
        mode: mode_from_u32(dec.mode),
        share_pm: dec.share_pm,
    };
    delay_ms(rs_dec, tier_from_u32(tier), base_delay_ms).unwrap_or(-1)
}

pub extern "C" fn sift_rs_pacer_cpu_slots(total_cores: i32) -> u32 {
    effective_cpu_slots(total_cores.max(1) as u32)
}

pub(crate) fn sift_rs_pacer_db_slot_start(db: u32) -> u32 {
    fmix32(db) % (PACER_DB_SLOTS as u32)
}

pub(crate) fn sift_rs_pacer_yield_slot(db: u32, rel: u32) -> u32 {
    let key = (u64::from(db) << 32) | u64::from(rel);
    (fmix64(key) % (LOCK_YIELD_SLOTS as u64)) as u32
}

pub(crate) fn sift_rs_pacer_wal_rel_slot(db: u32, rel: u32) -> u32 {
    let key = (u64::from(db) << 32) | u64::from(rel);
    (fmix64(key) % (WAL_REL_SLOTS as u64)) as u32
}

/// Update fast (1/16) and slow (1/256, floored at `LAT_FLOOR_US` and capped at `2 * base`)
/// foreground latency EWMAs directly on the DSM atomic slots.
///
/// # Safety
/// `ewma_ptr`, `base_ptr`, and `last_ts_ptr` must be valid aligned DSM `u64` atomics.
pub unsafe fn sift_rs_pacer_feed_fg(
    ewma_ptr: *mut u64,
    base_ptr: *mut u64,
    last_ts_ptr: *mut u64,
    usecs: i64,
    now_us: i64,
) {
    if ewma_ptr.is_null() || base_ptr.is_null() || last_ts_ptr.is_null() {
        return;
    }
    let sample = usecs.max(0) as u64;
    // SAFETY: caller passes valid aligned DSM atomic pointers.
    unsafe {
        let ewma_a = &*ewma_ptr.cast::<AtomicU64>();
        let base_a = &*base_ptr.cast::<AtomicU64>();
        let ts_a = &*last_ts_ptr.cast::<AtomicU64>();

        let ewma = ewma_a.load(Ordering::Relaxed);
        let base = base_a.load(Ordering::Relaxed);
        let new_ewma = if ewma == 0 {
            sample
        } else {
            ewma.saturating_mul(15).saturating_add(sample) >> 4
        };
        let new_base = if base == 0 {
            sample.max(LAT_FLOOR_US)
        } else {
            let capped = sample.min(base.saturating_mul(2));
            (base.saturating_mul(255).saturating_add(capped) >> 8).max(LAT_FLOOR_US)
        };
        ewma_a.store(new_ewma, Ordering::Relaxed);
        base_a.store(new_base, Ordering::Relaxed);
        ts_a.store(now_us as u64, Ordering::Relaxed);
    }
}

#[inline]
unsafe fn read_u64_relaxed(p: *const u64) -> u64 {
    #[cfg(miri)]
    {
        // SAFETY: caller guarantees `p` is readable; avoids SharedReadOnly -> SharedReadWrite retag under Miri.
        unsafe { *p }
    }
    #[cfg(not(miri))]
    {
        // SAFETY: caller guarantees `p` points to an aligned DSM `pg_atomic_uint64`.
        unsafe { (&*p.cast::<AtomicU64>()).load(Ordering::Relaxed) }
    }
}

/// Apply one pacer telemetry sample step (smoothing, idle decay, decision, deferral reset).
///
/// # Safety
/// All pointers must point to valid DSM `SiftPacerForeground` / `SiftPacerWorker` atomic fields.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_pacer_apply_sample(
    fg_ewma: *mut u64,
    fg_base: *const u64,
    fg_last_ts: *const u64,
    w_active_oltp: *mut u32,
    w_mode: *mut u32,
    w_share_pm: *mut u32,
    w_eff_delay: *mut u32,
    w_deferred_since: *mut u64,
    w_defer_until: *mut u64,
    running: u32,
    observer: bool,
    cpus: i32,
    base_delay_ms: i32,
    now_us: i64,
) {
    // SAFETY: caller guarantees all DSM atomic pointers are valid and aligned.
    unsafe {
        let ewma_a = &*fg_ewma.cast::<AtomicU64>();
        let active_a = &*w_active_oltp.cast::<AtomicU32>();
        let mode_a = &*w_mode.cast::<AtomicU32>();
        let share_a = &*w_share_pm.cast::<AtomicU32>();
        let delay_a = &*w_eff_delay.cast::<AtomicU32>();
        let since_a = &*w_deferred_since.cast::<AtomicU64>();
        let until_a = &*w_defer_until.cast::<AtomicU64>();

        let raw = running.saturating_sub(u32::from(observer && running > 0));
        let prev = active_a.load(Ordering::Relaxed);
        let active = if raw >= prev { raw } else { (prev + raw) / 2 };

        let last_fg = read_u64_relaxed(fg_last_ts) as i64;
        let idle_lim = if active == 0 { FG_QUIET_US } else { FG_IDLE_US };
        let base_val = read_u64_relaxed(fg_base);
        if now_us.saturating_sub(last_fg) >= idle_lim {
            ewma_a.store(base_val, Ordering::Relaxed);
        }
        let ewma_val = ewma_a.load(Ordering::Relaxed);
        let load = PaceLoad {
            active_oltp: active,
            cpu_slots: effective_cpu_slots(cpus.max(1) as u32),
            lat_ewma_us: ewma_val,
            lat_base_us: base_val,
            lock_yields: 0,
        };
        let mut d = decide(load);
        let until = until_a.load(Ordering::Relaxed) as i64;
        if d.mode == PacerMode::Throttled && now_us < until {
            d.mode = PacerMode::Deferred;
        }
        if (d.mode as u32) < (PacerMode::Throttled as u32) {
            since_a.store(0, Ordering::Relaxed);
            until_a.store(0, Ordering::Relaxed);
        }
        active_a.store(active, Ordering::Relaxed);
        share_a.store(d.share_pm.max(0) as u32, Ordering::Relaxed);
        mode_a.store(d.mode as u32, Ordering::Relaxed);
        let p1_delay = delay_ms(d, PacerTier::P1, base_delay_ms)
            .unwrap_or(0)
            .max(0) as u32;
        delay_a.store(p1_delay, Ordering::Relaxed);
    }
}

/// Compute per-relation WAL boost percentage (`100`, `150`, or `200`).
pub fn sift_rs_pacer_rel_wal_boost_pct(bytes: u64, elapsed_us: i64) -> i32 {
    if bytes == 0 {
        return 100;
    }
    let denom = elapsed_us.max(100_000) as u64;
    let rate_kbps = bytes.saturating_mul(1000) / denom;
    if rate_kbps >= 8192 {
        200
    } else if rate_kbps >= 2048 {
        150
    } else {
        100
    }
}

/// Compute effective maintenance WAL rate ceiling in KiB/s (`sift_pacer_wal_rate_kbps`).
pub fn sift_rs_pacer_wal_rate_kbps(
    configured_rate: i32,
    mode: u32,
    is_p0_unconfigured: bool,
    boost_pct: i32,
    has_sync_standby: bool,
    sync_standby_lag: u64,
) -> i32 {
    const MODERATE_CEILING: i32 = 4096;
    let mut ceiling = match mode_from_u32(mode) {
        PacerMode::Full => 8192,
        PacerMode::Moderate => MODERATE_CEILING,
        PacerMode::Throttled | PacerMode::Deferred => 1024,
    };
    if configured_rate > 0 {
        ceiling = ceiling.min(configured_rate);
    }
    if is_p0_unconfigured {
        ceiling = if mode_from_u32(mode) == PacerMode::Moderate {
            ceiling.saturating_mul(boost_pct) / 100
        } else {
            ceiling.max(MODERATE_CEILING)
        };
    }
    if has_sync_standby {
        ceiling = (ceiling / 2).max(1);
        if !is_p0_unconfigured && sync_standby_lag >= STANDBY_SLOW_LAG {
            ceiling = ceiling.min(1024);
        }
    }
    ceiling
}

/// Compute whether a worker of `tier` should yield to a higher tier starved within `naptime_ms`.
///
/// # Safety
/// `starved_at` must point to an array of 4 aligned DSM `u64` atomics (`SIFT_TIERS`).
pub unsafe fn sift_rs_pacer_should_yield(
    starved_at: *const u64,
    tier: u32,
    naptime_ms: i32,
    now_us: i64,
) -> bool {
    if starved_at.is_null() {
        return false;
    }
    let window = i64::from(naptime_ms.max(1000)) * 1000;
    let limit = (tier as usize).min(PacerTier::COUNT);
    for higher in 0..limit {
        // SAFETY: `higher < 4` within caller's `starved_at[4]` array.
        let ts = unsafe { read_u64_relaxed(starved_at.add(higher)) } as i64;
        if now_us.saturating_sub(ts) < window {
            return true;
        }
    }
    false
}

/// Evaluate cold-turn state (`0 = COLD_GO, 1 = COLD_PASS, 2 = COLD_WAIT`).
///
/// # Safety
/// `deferred_since`, `defer_until`, and `pass_out` must be valid pointers.
pub unsafe fn sift_rs_pacer_cold_turn(
    deferred_since: *mut u64,
    defer_until: *mut u64,
    rel_yielded: bool,
    throttled: bool,
    now_us: i64,
    pass_out: *mut u64,
) -> u8 {
    if rel_yielded {
        return 2;
    }
    if !throttled {
        return 0;
    }
    // SAFETY: caller guarantees valid aligned DSM atomic pointers and writable `pass_out`.
    unsafe {
        let since_a = &*deferred_since.cast::<AtomicU64>();
        let until_a = &*defer_until.cast::<AtomicU64>();
        if since_a
            .compare_exchange(0, now_us as u64, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            until_a.store(
                now_us.saturating_add(DEFER_CAP_US) as u64,
                Ordering::Release,
            );
        }
        let pass = until_a.load(Ordering::Acquire);
        if !pass_out.is_null() {
            *pass_out = pass;
        }
        if pass != 0 && now_us >= pass as i64 {
            1
        } else {
            2
        }
    }
}

/// Decide whether deferral should be logged at `LOG` (true) vs `DEBUG1` (false).
///
/// # Safety
/// `deferred_since` and `defer_logged_at` must be valid aligned DSM `u64` atomics.
pub(crate) unsafe fn sift_rs_pacer_defer_log_due(
    deferred_since: *const u64,
    defer_logged_at: *mut u64,
    now_us: i64,
) -> bool {
    if deferred_since.is_null() || defer_logged_at.is_null() {
        return false;
    }
    // SAFETY: pointers validated.
    unsafe {
        let since = (&*deferred_since.cast::<AtomicU64>()).load(Ordering::Relaxed) as i64;
        let logged_a = &*defer_logged_at.cast::<AtomicU64>();
        let logged = logged_a.load(Ordering::Relaxed);
        since != 0
            && now_us.saturating_sub(since) >= DEFER_LOG_AFTER_US
            && now_us.saturating_sub(logged as i64) >= DEFER_LOG_EVERY_US
            && logged_a
                .compare_exchange(logged, now_us as u64, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
    }
}

/// Worker memory budget split across active workers, participants, and operators.
pub fn sift_rs_pacer_worker_budget_bytes(
    raw: usize,
    active_workers: i32,
    nparticipants: i32,
    noperators: i32,
    min_maint_bytes: usize,
) -> usize {
    let w = active_workers.max(1) as usize;
    let p = nparticipants.max(1) as usize;
    let o = noperators.max(1) as usize;
    let denom = w.saturating_mul(p).saturating_mul(o).max(1);
    let per_worker = raw / denom;
    per_worker.max(raw.min(min_maint_bytes))
}
