//! Host abstraction (`ShmHost`) decoupling SHM primitives from PostgreSQL's
//! `LWLock`/`Latch`/`DSM`/`DSA` layer vs a standalone multi-threaded test host.

use core::fmt;
use core::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Lock acquisition mode mirroring PG `LWLockMode`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LwMode {
    Shared = 0,
    Exclusive = 1,
}

/// Opaque DSA allocation handle (0 = invalid, matching `InvalidDsaPointer`).
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct DsaHandle(pub u64);

impl DsaHandle {
    pub const INVALID: Self = Self(0);

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.0 != 0
    }
}

/// Raw reader-writer lock primitive stored inline inside `#[repr(C)]` SHM layouts.
///
/// In standalone builds this implements a fair, panic-safe atomic reader-writer
/// spin/yield lock with zero heap allocations and a fixed, cache-friendly footprint.
/// Bit 31 marks exclusive ownership; low 31 bits count active shared readers.
#[repr(C)]
pub struct RawLwLock {
    state: AtomicU32,
    tranche: u32,
}

const EXCLUSIVE_BIT: u32 = 1 << 31;
const READER_MASK: u32 = EXCLUSIVE_BIT - 1;

impl RawLwLock {
    pub const fn new(tranche: u32) -> Self {
        Self {
            state: AtomicU32::new(0),
            tranche,
        }
    }

    #[inline]
    pub const fn tranche(&self) -> u32 {
        self.tranche
    }

    #[inline]
    pub fn try_acquire(&self, mode: LwMode) -> bool {
        match mode {
            LwMode::Exclusive => self
                .state
                .compare_exchange(0, EXCLUSIVE_BIT, Ordering::Acquire, Ordering::Relaxed)
                .is_ok(),
            LwMode::Shared => {
                let mut cur = self.state.load(Ordering::Relaxed);
                loop {
                    if (cur & EXCLUSIVE_BIT) != 0 || cur == READER_MASK {
                        return false;
                    }
                    match self.state.compare_exchange_weak(
                        cur,
                        cur + 1,
                        Ordering::Acquire,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => return true,
                        Err(actual) => cur = actual,
                    }
                }
            }
        }
    }

    pub fn acquire(&self, mode: LwMode) {
        let mut spins: u32 = 0;
        while !self.try_acquire(mode) {
            spins = spins.wrapping_add(1);
            if spins < 64 {
                core::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
        }
    }

    #[inline]
    pub fn release(&self, mode: LwMode) {
        match mode {
            LwMode::Exclusive => {
                let prev = self.state.fetch_and(!EXCLUSIVE_BIT, Ordering::Release);
                debug_assert!(
                    (prev & EXCLUSIVE_BIT) != 0,
                    "released unheld exclusive lock"
                );
            }
            LwMode::Shared => {
                let prev = self.state.fetch_sub(1, Ordering::Release);
                debug_assert!((prev & READER_MASK) > 0, "released unheld shared lock");
            }
        }
    }

    /// True if currently held in exclusive mode (diagnostic / debug assertion helper).
    #[inline]
    pub fn is_exclusive_held(&self) -> bool {
        (self.state.load(Ordering::Relaxed) & EXCLUSIVE_BIT) != 0
    }
}

impl Default for RawLwLock {
    fn default() -> Self {
        Self::new(0)
    }
}

impl fmt::Debug for RawLwLock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = self.state.load(Ordering::Relaxed);
        f.debug_struct("RawLwLock")
            .field("tranche", &self.tranche)
            .field("exclusive", &((s & EXCLUSIVE_BIT) != 0))
            .field("readers", &(s & READER_MASK))
            .finish()
    }
}

/// Host environment abstraction for SHM concurrency primitives.
///
/// Production builds bind this to PostgreSQL (`LWLock`, `Latch`, `DSM`, `DSA`,
/// `MyProcNumber`, `GetCurrentTimestamp`, `CHECK_FOR_INTERRUPTS`), while unit
/// and multi-threaded stress tests bind it to [`StdShmHost`].
pub trait ShmHost: Send + Sync {
    /// Logical backend / worker slot number (`0..max_backends`).
    fn my_procno(&self) -> u32;

    /// Monotonic or wall-clock timestamp in microseconds.
    fn now_us(&self) -> i64;

    /// Signal the latch belonging to `procno`.
    fn wake(&self, procno: u32);

    /// Park the calling thread until woken by [`Self::wake`] or `timeout_us` elapses.
    fn wait(&self, procno: u32, timeout_us: u64);

    /// Check whether the current operation has been interrupted/cancelled.
    fn is_cancelled(&self) -> bool {
        false
    }

    /// Allocate `bytes` from the simulated/PG DSA area; returns [`DsaHandle::INVALID`] on OOM.
    fn dsa_alloc(&self, bytes: usize) -> DsaHandle;

    /// Release a previously allocated DSA handle.
    fn dsa_free(&self, handle: DsaHandle);
}

struct ProcLatch {
    state: Mutex<bool>,
    cv: Condvar,
}

impl ProcLatch {
    fn new() -> Self {
        Self {
            state: Mutex::new(false),
            cv: Condvar::new(),
        }
    }
}

/// Standalone multi-threaded [`ShmHost`] backed by standard library primitives.
///
/// Supports deterministic virtual clocks (via [`Self::set_clock_us`]), per-procno
/// condvar latches for combiner wait/wake testing, simulated cancellation flags,
/// and an in-memory DSA slab allocator.
pub struct StdShmHost {
    latches: Vec<ProcLatch>,
    cancelled: Vec<AtomicU32>,
    clock_override: AtomicI64,
    next_dsa: AtomicU64,
    dsa_allocs: Mutex<HashMap<u64, Vec<u8>>>,
    dsm_segments: Mutex<HashMap<String, Arc<Vec<u8>>>>,
    dsa_fail_next: AtomicU32,
}

impl StdShmHost {
    /// Create a standalone host supporting up to `max_procs` concurrent workers.
    pub fn new(max_procs: usize) -> Self {
        let cap = max_procs.max(1);
        let mut latches = Vec::with_capacity(cap);
        let mut cancelled = Vec::with_capacity(cap);
        for _ in 0..cap {
            latches.push(ProcLatch::new());
            cancelled.push(AtomicU32::new(0));
        }
        Self {
            latches,
            cancelled,
            clock_override: AtomicI64::new(-1),
            next_dsa: AtomicU64::new(1),
            dsa_allocs: Mutex::new(HashMap::new()),
            dsm_segments: Mutex::new(HashMap::new()),
            dsa_fail_next: AtomicU32::new(0),
        }
    }

    /// Override `now_us()` with a deterministic virtual clock (`< 0` restores wall clock).
    pub fn set_clock_us(&self, ts_us: i64) {
        self.clock_override.store(ts_us, Ordering::Release);
    }

    /// Advance the virtual clock by `delta_us` (initializes to `delta_us` if unset).
    pub fn advance_clock_us(&self, delta_us: i64) -> i64 {
        let cur = self.clock_override.load(Ordering::Acquire);
        let next = if cur < 0 {
            delta_us
        } else {
            cur.saturating_add(delta_us)
        };
        self.clock_override.store(next, Ordering::Release);
        next
    }

    /// Mark a specific `procno` as cancelled (for combiner interrupt tests).
    pub fn set_cancelled(&self, procno: u32, flag: bool) {
        if let Some(slot) = self.cancelled.get(procno as usize) {
            slot.store(u32::from(flag), Ordering::Release);
        }
    }

    /// Check if `procno` is marked cancelled.
    pub fn proc_cancelled(&self, procno: u32) -> bool {
        self.cancelled
            .get(procno as usize)
            .is_some_and(|c| c.load(Ordering::Acquire) != 0)
    }

    /// Force the next `count` DSA allocations to return `DsaHandle::INVALID`.
    pub fn inject_dsa_oom(&self, count: u32) {
        self.dsa_fail_next.store(count, Ordering::Release);
    }

    /// Number of currently live DSA allocations (for leak assertions in tests).
    pub fn live_dsa_allocations(&self) -> usize {
        self.dsa_allocs.lock().map_or(0, |guard| guard.len())
    }

    /// Lookup or create a named simulated DSM segment.
    pub fn dsm_try_attach(&self, name: &str, bytes: usize) -> Option<Arc<Vec<u8>>> {
        let mut map = self.dsm_segments.lock().ok()?;
        let seg = map
            .entry(name.to_owned())
            .or_insert_with(|| Arc::new(vec![0u8; bytes]));
        Some(Arc::clone(seg))
    }

    /// Reset a latch after a wake (if already set).
    pub fn clear_latch(&self, procno: u32) {
        if let Some(latch) = self.latches.get(procno as usize)
            && let Ok(mut woken) = latch.state.lock()
        {
            *woken = false;
        }
    }
}

impl Default for StdShmHost {
    fn default() -> Self {
        Self::new(64)
    }
}

impl fmt::Debug for StdShmHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StdShmHost")
            .field("max_procs", &self.latches.len())
            .field(
                "clock_override",
                &self.clock_override.load(Ordering::Relaxed),
            )
            .field("live_dsa_allocs", &self.live_dsa_allocations())
            .finish()
    }
}

impl ShmHost for StdShmHost {
    fn my_procno(&self) -> u32 {
        // Stable per-thread index mapped into 0..latches.len()
        let tid = std::thread::current().id();
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in format!("{tid:?}").bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        (h as usize % self.latches.len()) as u32
    }

    fn now_us(&self) -> i64 {
        let ov = self.clock_override.load(Ordering::Acquire);
        if ov >= 0 {
            return ov;
        }
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_micros() as i64)
    }

    fn wake(&self, procno: u32) {
        if let Some(latch) = self.latches.get(procno as usize)
            && let Ok(mut woken) = latch.state.lock()
        {
            *woken = true;
            latch.cv.notify_one();
        }
    }

    fn wait(&self, procno: u32, timeout_us: u64) {
        let Some(latch) = self.latches.get(procno as usize) else {
            std::thread::yield_now();
            return;
        };
        if let Ok(mut woken) = latch.state.lock() {
            if *woken {
                *woken = false;
                return;
            }
            let dur = Duration::from_micros(timeout_us.max(1));
            if let Ok((mut guard, _)) = latch.cv.wait_timeout(woken, dur) {
                *guard = false;
            }
        }
    }

    fn is_cancelled(&self) -> bool {
        self.proc_cancelled(self.my_procno())
    }

    fn dsa_alloc(&self, bytes: usize) -> DsaHandle {
        let fail = self.dsa_fail_next.load(Ordering::Acquire);
        if fail > 0 {
            let _ = self.dsa_fail_next.compare_exchange(
                fail,
                fail - 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
            return DsaHandle::INVALID;
        }
        let id = self.next_dsa.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut map) = self.dsa_allocs.lock() {
            map.insert(id, vec![0u8; bytes]);
            DsaHandle(id)
        } else {
            DsaHandle::INVALID
        }
    }

    fn dsa_free(&self, handle: DsaHandle) {
        if !handle.is_valid() {
            return;
        }
        if let Ok(mut map) = self.dsa_allocs.lock() {
            map.remove(&handle.0);
        }
    }
}
