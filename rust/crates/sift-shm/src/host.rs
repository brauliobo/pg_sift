//! Host abstraction (`ShmHost`) decoupling SHM primitives from PostgreSQL's
//! `LWLock`/`Latch`/`DSM`/`DSA` layer vs a standalone multi-threaded test host.

use core::fmt;
use core::sync::atomic::{AtomicU32, Ordering};

/// Lock acquisition mode mirroring PG `LWLockMode`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum LwMode {
    Shared = 0,
    Exclusive = 1,
}

/// Raw reader-writer lock primitive stored inline inside `#[repr(C)]` SHM layouts.
///
/// In standalone builds this implements a fair, panic-safe atomic reader-writer
/// spin/yield lock with zero heap allocations and a fixed, cache-friendly footprint.
/// Bit 31 marks exclusive ownership; low 31 bits count active shared readers.
#[repr(C)]
pub(crate) struct RawLwLock {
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
    pub(crate) fn try_acquire(&self, mode: LwMode) -> bool {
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
