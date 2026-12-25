//! Compile-time lock-ordered shared-memory locks, seqlocks, and verified DSM regions.
//!
//! # Compile-Time Lock Ordering
//! Every [`ShmLock<T, LEVEL>`] carries a `const LEVEL: u8` in its type. Acquiring
//! a lock requires a [`LockToken<HELD>`] proving no lock with level `>= HELD` is
//! currently held, and enforces `const { assert!(HELD < LEVEL) }` at compile time.
//! Attempting to acquire a lower or equal level lock while holding a higher level
//! lock fails to compile.

use core::cell::UnsafeCell;
use core::fmt;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::host::{LwMode, RawLwLock};

/// Strict compile-time lock-ordering levels (mirrors `test/t/maint/lock_order.sh`).
pub const LEVEL_NONE: u8 = 0;
/// `MetaLeaseTable::claim[shard]` — serializes slot eviction with `drain_leased_pages`.
pub const LEVEL_CLAIM_SHARD: u8 = 10;
/// `LeaseSlot::lock` — protects chunk grow and page pool refills/retires on one slot.
pub const LEVEL_LEASE_SLOT: u8 = 20;
/// `RetiredPools::shard[s]` — retired page pools table.
pub const LEVEL_RETIRED: u8 = 30;
/// `TidLeaseTable::unleased` — exact open-addressed unleased TID locator table.
pub const LEVEL_UNLEASED: u8 = 35;
/// `ShmDHash::shard[s]` — 64-shard dynamically-growing hash table.
pub const LEVEL_DHASH_SHARD: u8 = 40;
/// `MaintScheduler::state` — 65536-slot maintenance scheduler queue.
pub const LEVEL_MAINT_SCHED: u8 = 50;
/// `QuarRegistry::table` — quarantine registry table.
pub const LEVEL_QUAR_SHM: u8 = 60;

/// Build-ID tag length matching `SIFT_DSM_CODE_ID_BYTES`.
pub const SIFT_DSM_CODE_ID_BYTES: usize = 16;

/// Zero-sized capability token proving the caller holds no lock with level `> MAX_HELD`.
///
/// `!Send` and `!Sync` so a lock-level proof cannot be smuggled across threads.
pub struct LockToken<const MAX_HELD: u8>(PhantomData<*mut ()>);

impl LockToken<LEVEL_NONE> {
    /// Mint a root lock token proving no SHM locks are currently held on this call path.
    #[inline]
    pub const fn root() -> Self {
        Self(PhantomData)
    }
}

impl<const MAX_HELD: u8> LockToken<MAX_HELD> {
    #[inline]
    const fn new_internal() -> Self {
        Self(PhantomData)
    }
}

impl<const MAX_HELD: u8> fmt::Debug for LockToken<MAX_HELD> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LockToken")
            .field("max_held", &MAX_HELD)
            .finish()
    }
}

/// Shared-memory lock owning `T` in-place inside a cache-line-aligned `#[repr(C)]` layout.
///
/// `T` is completely inaccessible except through [`ShmWriteGuard`] or [`ShmReadGuard`],
/// which can only be obtained with a strictly lower [`LockToken`].
#[repr(C, align(64))]
pub struct ShmLock<T, const LEVEL: u8> {
    raw: RawLwLock,
    data: UnsafeCell<T>,
}

// SAFETY: `ShmLock<T, LEVEL>` synchronizes all concurrent access to `T` via `RawLwLock`:
// exclusive access requires `T: Send`, shared access across threads requires `T: Send + Sync`.
unsafe impl<T: Send, const LEVEL: u8> Send for ShmLock<T, LEVEL> {}
// SAFETY: Shared references to `ShmLock<T, LEVEL>` only yield `&T` under shared lock or
// `&mut T` under exclusive lock, which is sound when `T: Send + Sync`.
unsafe impl<T: Send + Sync, const LEVEL: u8> Sync for ShmLock<T, LEVEL> {}

impl<T, const LEVEL: u8> ShmLock<T, LEVEL> {
    /// Construct a new lock-protected value at ordering level `LEVEL`.
    pub const fn new(value: T, tranche: u32) -> Self {
        Self {
            raw: RawLwLock::new(tranche),
            data: UnsafeCell::new(value),
        }
    }

    /// Acquire exclusive (`LW_EXCLUSIVE`) access.
    ///
    /// Fails to compile if `HELD >= LEVEL`.
    #[inline]
    pub fn write<'a, const HELD: u8>(
        &'a self,
        _tok: &'a mut LockToken<HELD>,
    ) -> (ShmWriteGuard<'a, T, LEVEL>, LockToken<LEVEL>) {
        const {
            assert!(
                HELD < LEVEL,
                "SHM lock order violation: HELD must be < LEVEL"
            )
        };
        self.raw.acquire(LwMode::Exclusive);
        (ShmWriteGuard { lock: self }, LockToken::new_internal())
    }

    /// Attempt non-blocking exclusive (`LW_EXCLUSIVE`) acquisition.
    ///
    /// Fails to compile if `HELD >= LEVEL`.
    #[inline]
    pub fn try_write<'a, const HELD: u8>(
        &'a self,
        _tok: &'a mut LockToken<HELD>,
    ) -> Option<(ShmWriteGuard<'a, T, LEVEL>, LockToken<LEVEL>)> {
        const {
            assert!(
                HELD < LEVEL,
                "SHM lock order violation: HELD must be < LEVEL"
            )
        };
        if self.raw.try_acquire(LwMode::Exclusive) {
            Some((ShmWriteGuard { lock: self }, LockToken::new_internal()))
        } else {
            None
        }
    }

    /// Acquire shared (`LW_SHARED`) access.
    ///
    /// Fails to compile if `HELD >= LEVEL`.
    #[inline]
    pub fn read<'a, const HELD: u8>(
        &'a self,
        _tok: &'a LockToken<HELD>,
    ) -> (ShmReadGuard<'a, T, LEVEL>, LockToken<LEVEL>) {
        const {
            assert!(
                HELD < LEVEL,
                "SHM lock order violation: HELD must be < LEVEL"
            )
        };
        self.raw.acquire(LwMode::Shared);
        (ShmReadGuard { lock: self }, LockToken::new_internal())
    }

    /// Attempt non-blocking shared (`LW_SHARED`) acquisition.
    ///
    /// Fails to compile if `HELD >= LEVEL`.
    #[inline]
    pub fn try_read<'a, const HELD: u8>(
        &'a self,
        _tok: &'a LockToken<HELD>,
    ) -> Option<(ShmReadGuard<'a, T, LEVEL>, LockToken<LEVEL>)> {
        const {
            assert!(
                HELD < LEVEL,
                "SHM lock order violation: HELD must be < LEVEL"
            )
        };
        if self.raw.try_acquire(LwMode::Shared) {
            Some((ShmReadGuard { lock: self }, LockToken::new_internal()))
        } else {
            None
        }
    }

    /// Direct mutable access when the caller owns `&mut self` exclusively.
    #[inline]
    pub fn get_mut(&mut self) -> &mut T {
        self.data.get_mut()
    }

    /// Consume the lock and return the inner value.
    #[inline]
    pub fn into_inner(self) -> T {
        self.data.into_inner()
    }
}

impl<T: Default, const LEVEL: u8> Default for ShmLock<T, LEVEL> {
    fn default() -> Self {
        Self::new(T::default(), 0)
    }
}

impl<T: fmt::Debug, const LEVEL: u8> fmt::Debug for ShmLock<T, LEVEL> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShmLock")
            .field("level", &LEVEL)
            .field("raw", &self.raw)
            .finish()
    }
}

/// Exclusive lock guard for [`ShmLock<T, LEVEL>`]. Releases on drop (panic-safe).
pub struct ShmWriteGuard<'a, T, const LEVEL: u8> {
    lock: &'a ShmLock<T, LEVEL>,
}

impl<T, const LEVEL: u8> Deref for ShmWriteGuard<'_, T, LEVEL> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: We hold `self.lock.raw` in `LwMode::Exclusive`, guaranteeing unique access.
        unsafe { &*self.lock.data.get() }
    }
}

impl<T, const LEVEL: u8> DerefMut for ShmWriteGuard<'_, T, LEVEL> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: We hold `self.lock.raw` in `LwMode::Exclusive`, guaranteeing unique mutable access.
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T, const LEVEL: u8> Drop for ShmWriteGuard<'_, T, LEVEL> {
    #[inline]
    fn drop(&mut self) {
        self.lock.raw.release(LwMode::Exclusive);
    }
}

impl<T: fmt::Debug, const LEVEL: u8> fmt::Debug for ShmWriteGuard<'_, T, LEVEL> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShmWriteGuard")
            .field("level", &LEVEL)
            .field("value", &**self)
            .finish()
    }
}

/// Shared lock guard for [`ShmLock<T, LEVEL>`]. Releases on drop (panic-safe).
pub struct ShmReadGuard<'a, T, const LEVEL: u8> {
    lock: &'a ShmLock<T, LEVEL>,
}

impl<T, const LEVEL: u8> Deref for ShmReadGuard<'_, T, LEVEL> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: We hold `self.lock.raw` in `LwMode::Shared`, forbidding any concurrent writer.
        unsafe { &*self.lock.data.get() }
    }
}

impl<T, const LEVEL: u8> Drop for ShmReadGuard<'_, T, LEVEL> {
    #[inline]
    fn drop(&mut self) {
        self.lock.raw.release(LwMode::Shared);
    }
}

impl<T: fmt::Debug, const LEVEL: u8> fmt::Debug for ShmReadGuard<'_, T, LEVEL> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShmReadGuard")
            .field("level", &LEVEL)
            .field("value", &**self)
            .finish()
    }
}

/// Exclusive writer bit in [`Seqlock::state`]; lower 31 bits count active readers.
const SEQLOCK_WRITE_LOCKED: u32 = 1 << 31;

/// Sequence-versioned reader-writer lock for `Copy` payloads in shared memory.
///
/// Even sequence numbers indicate a stable snapshot; odd sequence numbers indicate
/// a writer is mutating the payload. Pure-atomic reader/writer synchronization in
/// `state` allows typed `T` copies with zero data races and without touching
/// uninitialized struct padding bytes as raw `u8`.
#[repr(C, align(64))]
pub struct Seqlock<T: Copy> {
    seq: AtomicU64,
    state: AtomicU32,
    _marker: PhantomData<T>,
    data: UnsafeCell<T>,
}

// SAFETY: `Seqlock<T>` serializes writers and coordinates readers via atomic `state`
// so `self.data` is read only when no writer is active and mutated only with zero readers.
unsafe impl<T: Copy + Send> Send for Seqlock<T> {}
// SAFETY: Concurrent readers and writers are synchronized by Acquire/Release on `state`.
unsafe impl<T: Copy + Send> Sync for Seqlock<T> {}

/// Panic-safe writer guard that restores `seq` to an even value and clears `SEQLOCK_WRITE_LOCKED`.
struct SeqlockWriteGuard<'a, T: Copy> {
    lock: &'a Seqlock<T>,
    finish_seq: u64,
}

impl<T: Copy> Drop for SeqlockWriteGuard<'_, T> {
    #[inline]
    fn drop(&mut self) {
        self.lock.seq.store(self.finish_seq, Ordering::Release);
        self.lock
            .state
            .fetch_and(!SEQLOCK_WRITE_LOCKED, Ordering::Release);
    }
}

impl<T: Copy> Seqlock<T> {
    /// Construct a seqlock initialized with `value` at sequence 0 (stable).
    pub const fn new(value: T) -> Self {
        Self {
            seq: AtomicU64::new(0),
            state: AtomicU32::new(0),
            _marker: PhantomData,
            data: UnsafeCell::new(value),
        }
    }

    /// Current sequence counter (even = stable, odd = write in progress).
    #[inline]
    pub fn version(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    #[inline]
    fn wait_for_readers(&self) {
        let mut spins: u32 = 0;
        while (self.state.load(Ordering::Acquire) & !SEQLOCK_WRITE_LOCKED) != 0 {
            spins = spins.wrapping_add(1);
            if spins < 64 {
                core::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
        }
    }

    #[inline]
    fn try_lock_write(&self) -> Option<SeqlockWriteGuard<'_, T>> {
        let mut s = self.state.load(Ordering::Relaxed);
        loop {
            if (s & SEQLOCK_WRITE_LOCKED) != 0 {
                return None;
            }
            match self.state.compare_exchange_weak(
                s,
                s | SEQLOCK_WRITE_LOCKED,
                Ordering::Acquire,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => s = actual,
            }
        }
        self.wait_for_readers();
        let v = self.seq.load(Ordering::Relaxed);
        self.seq.store(v.wrapping_add(1), Ordering::Release);
        Some(SeqlockWriteGuard {
            lock: self,
            finish_seq: v,
        })
    }

    #[inline]
    fn lock_write(&self) -> SeqlockWriteGuard<'_, T> {
        let mut spins: u32 = 0;
        loop {
            if let Some(guard) = self.try_lock_write() {
                return guard;
            }
            spins = spins.wrapping_add(1);
            if spins < 64 {
                core::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
        }
    }

    /// Try to acquire the writer turn without spinning and update the value.
    ///
    /// Returns `true` if the write succeeded, `false` if another writer was active
    /// or `f` returned `false` (in which case the payload is left untouched).
    pub fn try_update<F>(&self, f: F) -> bool
    where
        F: FnOnce(&mut T) -> bool,
    {
        let Some(mut guard) = self.try_lock_write() else {
            return false;
        };
        // SAFETY: `guard` guarantees exclusive write access with zero active readers.
        let mut copy = unsafe { *self.data.get() };
        if f(&mut copy) {
            // SAFETY: `guard` guarantees exclusive write access with zero active readers.
            unsafe {
                *self.data.get() = copy;
            }
            guard.finish_seq = guard.finish_seq.wrapping_add(2);
            true
        } else {
            false
        }
    }

    /// Spin until writer turn is acquired, then replace the stored payload.
    pub fn write(&self, value: T) {
        let mut guard = self.lock_write();
        // SAFETY: `guard` guarantees exclusive write access with zero active readers.
        unsafe {
            *self.data.get() = value;
        }
        guard.finish_seq = guard.finish_seq.wrapping_add(2);
    }

    /// Read a consistent copy of `T`, retrying up to `max_tries` if a writer holds the lock.
    /// Returns `None` if writers continuously interfered for all attempts.
    pub fn try_read_copy(&self, max_tries: usize) -> Option<T> {
        for _ in 0..max_tries {
            let mut s = self.state.load(Ordering::Relaxed);
            while (s & SEQLOCK_WRITE_LOCKED) == 0 {
                if s >= SEQLOCK_WRITE_LOCKED - 1 {
                    break;
                }
                match self.state.compare_exchange_weak(
                    s,
                    s + 1,
                    Ordering::Acquire,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => {
                        // SAFETY: Reader count > 0 with `SEQLOCK_WRITE_LOCKED == 0`, so no
                        // writer can mutate `self.data` until our Release decrement below.
                        let copy = unsafe { *self.data.get() };
                        self.state.fetch_sub(1, Ordering::Release);
                        return Some(copy);
                    }
                    Err(actual) => s = actual,
                }
            }
            core::hint::spin_loop();
        }
        None
    }

    /// Read a consistent copy of `T`, spinning until stable.
    pub fn read_copy(&self) -> T {
        let mut spins: u32 = 0;
        loop {
            if let Some(val) = self.try_read_copy(16) {
                return val;
            }
            spins = spins.wrapping_add(1);
            if spins < 32 {
                core::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
        }
    }
}

impl<T: Copy + Default> Default for Seqlock<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: Copy + fmt::Debug> fmt::Debug for Seqlock<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Seqlock")
            .field("version", &self.version())
            .field("value", &self.try_read_copy(4))
            .finish()
    }
}

/// Errors returned when validating or attaching a [`ShmRegion<T>`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ShmRegionError {
    NullPointer,
    Misaligned { required: usize, actual: usize },
    TooSmall { required: usize, actual: usize },
    CodeIdMismatch,
}

/// Build-ID tagged, size/alignment-verified typed view over a shared-memory region.
pub struct ShmRegion<T> {
    ptr: NonNull<T>,
    code_id: [u8; SIFT_DSM_CODE_ID_BYTES],
}

// SAFETY: `ShmRegion<T>` provides only shared `&T` access to pinned SHM memory whose
// lifetime spans the backend process; `T: Sync` ensures safe cross-thread sharing.
unsafe impl<T: Sync> Send for ShmRegion<T> {}
// SAFETY: `ShmRegion<T>` only hands out `&T`, sound when `T: Sync`.
unsafe impl<T: Sync> Sync for ShmRegion<T> {}

impl<T> ShmRegion<T> {
    /// Validate a raw shared-memory pointer against `T`'s size, alignment, and expected build ID.
    ///
    /// # Safety
    /// If `raw` is non-null, properly aligned, and `bytes >= size_of::<T>()`, the caller
    /// must guarantee the backing region contains an initialized `T` that remains live
    /// for at least the lifetime of the returned `ShmRegion<T>`.
    pub unsafe fn from_raw(
        raw: *mut u8,
        bytes: usize,
        expected_code_id: [u8; SIFT_DSM_CODE_ID_BYTES],
        actual_code_id: [u8; SIFT_DSM_CODE_ID_BYTES],
    ) -> Result<Self, ShmRegionError> {
        if expected_code_id != actual_code_id {
            return Err(ShmRegionError::CodeIdMismatch);
        }
        let Some(nn) = NonNull::new(raw) else {
            return Err(ShmRegionError::NullPointer);
        };
        let req_align = core::mem::align_of::<T>();
        let actual_addr = nn.as_ptr() as usize;
        if !actual_addr.is_multiple_of(req_align) {
            return Err(ShmRegionError::Misaligned {
                required: req_align,
                actual: actual_addr,
            });
        }
        let req_size = core::mem::size_of::<T>();
        if bytes < req_size {
            return Err(ShmRegionError::TooSmall {
                required: req_size,
                actual: bytes,
            });
        }
        Ok(Self {
            ptr: nn.cast::<T>(),
            code_id: actual_code_id,
        })
    }

    #[inline]
    pub const fn code_id(&self) -> [u8; SIFT_DSM_CODE_ID_BYTES] {
        self.code_id
    }

    #[inline]
    pub fn get(&self) -> &T {
        // SAFETY: Validated non-null, aligned, sized, and live per `from_raw`'s contract.
        unsafe { self.ptr.as_ref() }
    }
}

impl<T> Deref for ShmRegion<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        self.get()
    }
}

impl<T> fmt::Debug for ShmRegion<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShmRegion")
            .field("ptr", &self.ptr)
            .field("code_id", &self.code_id)
            .finish()
    }
}
