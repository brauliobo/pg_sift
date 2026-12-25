//! Unified WAL rate token-bucket and per-16-page OLTP pacing deadline (`src/core/maint/pace.c`).

use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::SIFT_RS_BLCKSZ;

/// Number of pages per OLTP pacer sleep unit (16 × 8 KiB = 128 KiB).
pub const PACE_UNIT_PAGES: u64 = 16;
/// Default Format-2 step write budget (64 MiB).
pub const STEP_BUDGET_DEFAULT_BYTES: u64 = 64 << 20;
/// Reduced Format-2 step write budget when a synchronous standby is streaming (32 MiB).
pub const STEP_BUDGET_SYNC_STANDBY_BYTES: u64 = 32 << 20;

use sift_abi::pg::USECS_PER_SEC;

/// Accumulate `npages` and return how many full `PACE_UNIT_PAGES` (16-page) units completed.
#[inline]
pub fn pace_units(acc: &mut u64, npages: u64) -> u32 {
    *acc = acc.saturating_add(npages);
    let units = (*acc / PACE_UNIT_PAGES) as u32;
    *acc %= PACE_UNIT_PAGES;
    units
}

/// Unified absolute pacing deadline in microseconds combining WAL token-bucket due time
/// and per-16-page OLTP sleep delay (`sift_f2_pace_deadline_us`).
#[inline]
pub const fn pace_deadline_us(now_us: u64, wal_due_us: u64, units: u32, delay_ms: i32) -> u64 {
    let page_due = if delay_ms > 0 {
        now_us.saturating_add(
            (units as u64)
                .saturating_mul(delay_ms as u64)
                .saturating_mul(1_000),
        )
    } else {
        now_us
    };
    let a = if now_us > wal_due_us {
        now_us
    } else {
        wal_due_us
    };
    if a > page_due { a } else { page_due }
}

/// Format-2 maintenance step write budget (`sift_f2_step_budget`).
#[inline]
pub const fn f2_step_budget(sync_standby_active: bool) -> u64 {
    if sync_standby_active {
        STEP_BUDGET_SYNC_STANDBY_BYTES
    } else {
        STEP_BUDGET_DEFAULT_BYTES
    }
}

/// Lock-free atomic token-bucket WAL rate pacer (`wal_reserve` in `src/core/maint/pace.c`).
#[derive(Debug, Default)]
pub struct WalRateBucket {
    next_us: AtomicU64,
}

impl WalRateBucket {
    pub const fn new() -> Self {
        Self {
            next_us: AtomicU64::new(0),
        }
    }

    /// Reserve `bytes` at rate `kbps` KiB/s starting from `now_us`, carrying at most
    /// one 16-page batch of idle burst credit. Returns the absolute due timestamp in µs.
    ///
    /// If `kbps <= 0` or `bytes == 0`, returns `now_us` without throttling.
    pub fn reserve(&self, now_us: u64, bytes: u64, kbps: i32) -> u64 {
        Self::reserve_atomic(&self.next_us, now_us, bytes, kbps)
    }

    /// Lock-free reservation against a shared `AtomicU64` bucket (e.g. PG DSM `pg_atomic_uint64`).
    pub fn reserve_atomic(atom: &AtomicU64, now_us: u64, bytes: u64, kbps: i32) -> u64 {
        if kbps <= 0 || bytes == 0 {
            return now_us;
        }
        let rate = (kbps as u64).saturating_mul(1024);
        let burst = PACE_UNIT_PAGES
            .saturating_mul(SIFT_RS_BLCKSZ as u64)
            .saturating_mul(USECS_PER_SEC as u64)
            / rate;
        let cost = bytes
            .saturating_mul(USECS_PER_SEC as u64)
            .saturating_add(rate - 1)
            / rate;

        let mut next = atom.load(Ordering::Acquire);
        loop {
            let floor = now_us.saturating_sub(burst.min(now_us));
            let due = next.max(floor).saturating_add(cost);
            match atom.compare_exchange_weak(next, due, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return due,
                Err(actual) => next = actual,
            }
        }
    }

    #[inline]
    pub fn next_due_us(&self) -> u64 {
        self.next_us.load(Ordering::Acquire)
    }

    #[inline]
    pub fn reset(&self) {
        self.next_us.store(0, Ordering::Release);
    }
}
