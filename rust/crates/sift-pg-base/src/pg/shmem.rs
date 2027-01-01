use core::cell::{Cell, UnsafeCell};
use core::ffi::c_int;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};

use sift_pg_sys::pg::{
    LWLock, LWLockAcquire, LWLockConditionalAcquire, LWLockInitialize, LWLockMode, LWLockRelease, slock_t,
};

crate::pg_backend_local! {
    static HELD: Cell<u32> = const { Cell::new(0) };
}

/// Makes a new shared table in zeroed memory. The second argument is the one of its registration.
pub type SiftDsmInitFn = unsafe extern "C" fn(*mut core::ffi::c_void, *mut core::ffi::c_void);

/// Locks that one process may hold through [`ShmGuard`]s. PostgreSQL raises an error at 200, so taking
/// a lock below this limit cannot fail.
const MAX_HELD: u32 = 160;

/// The same limit for [`ShmLock::lock_to_finish`].
const MAX_HELD_TO_FINISH: u32 = 199;

/// A value in shared memory with the PostgreSQL lock that protects it. Only a guard gives access.
#[repr(C)]
pub struct ShmLock<T> {
    lock: UnsafeCell<LWLock>,
    value: UnsafeCell<T>,
}

impl<T> core::fmt::Debug for ShmLock<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("ShmLock")
    }
}

/// A lock that this process holds until the value is dropped.
#[derive(Debug)]
struct HeldLock<'a> {
    lock: &'a UnsafeCell<LWLock>,
    backend_only: PhantomData<*mut ()>,
}

fn assert_room(limit: u32) {
    assert!(HELD.with(Cell::get) < limit, "too many shared memory locks");
}

impl<'a> HeldLock<'a> {
    /// Counts a lock that was just taken.
    #[inline]
    fn taken(lock: &'a UnsafeCell<LWLock>) -> Self {
        HELD.with(|held| held.set(held.get() + 1));
        Self { lock, backend_only: PhantomData }
    }
}

impl Drop for HeldLock<'_> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: `taken` was called for a lock that was just taken. PostgreSQL releases it by itself only
        // at the end of a transaction that failed, when no Rust frame of the statement is left.
        unsafe { LWLockRelease(self.lock.get()) };
        HELD.with(|held| held.set(held.get() - 1));
    }
}

impl<T> ShmLock<T> {
    /// Makes the lock ready to use and lets `fill` change the value.
    ///
    /// # Safety
    /// `at` must point to writable memory that no other process uses yet and that holds a valid `T`.
    pub unsafe fn init(at: *mut Self, tranche: c_int, fill: impl FnOnce(&mut T)) {
        // SAFETY: the caller passes memory of its own.
        unsafe {
            LWLockInitialize((&raw mut (*at).lock).cast(), tranche);
            fill(&mut *(*at).value.get());
        }
    }

    /// The tranche that names the lock in the wait events; it is set once, with the lock.
    pub fn tranche(&self) -> c_int {
        // SAFETY: `init` wrote the lock before anyone could reach it, and nothing changes its tranche.
        c_int::from(unsafe { (*self.lock.get()).tranche })
    }

    /// Waits for the lock, to change the value.
    #[inline]
    pub fn lock(&self) -> ShmGuard<'_, T> {
        ShmGuard(self.wait(LWLockMode::LW_EXCLUSIVE, MAX_HELD))
    }

    /// Waits for the lock like [`lock`](Self::lock), to finish work that other processes wait for. It also
    /// gets the locks that `lock` leaves free.
    #[inline]
    pub fn lock_to_finish(&self) -> ShmGuard<'_, T> {
        ShmGuard(self.wait(LWLockMode::LW_EXCLUSIVE, MAX_HELD_TO_FINISH))
    }

    /// Waits until no process changes the value.
    #[inline]
    pub fn read(&self) -> ShmReadGuard<'_, T> {
        self.wait(LWLockMode::LW_SHARED, MAX_HELD)
    }

    /// Takes the lock if nobody holds it.
    #[inline]
    pub fn try_lock(&self) -> Option<ShmGuard<'_, T>> {
        assert_room(MAX_HELD);
        // SAFETY: as in `wait`.
        let got = unsafe { LWLockConditionalAcquire(self.lock.get(), LWLockMode::LW_EXCLUSIVE) };
        got.then(|| ShmGuard(ShmReadGuard { _held: HeldLock::taken(&self.lock), value: &self.value }))
    }

    #[inline]
    fn wait(&self, mode: LWLockMode, limit: u32) -> ShmReadGuard<'_, T> {
        assert_room(limit);
        // SAFETY: this is the backend thread and it holds fewer locks than PostgreSQL allows.
        unsafe { LWLockAcquire(self.lock.get(), mode) };
        ShmReadGuard { _held: HeldLock::taken(&self.lock), value: &self.value }
    }
}

/// The value of a [`ShmLock`] while this process alone may use it.
#[derive(Debug)]
pub struct ShmGuard<'a, T>(ShmReadGuard<'a, T>);

impl<T> Deref for ShmGuard<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for ShmGuard<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the lock is held exclusively until this guard is dropped.
        unsafe { &mut *self.0.value.get() }
    }
}

/// The value of a [`ShmLock`] while no process may change it.
#[derive(Debug)]
pub struct ShmReadGuard<'a, T> {
    _held: HeldLock<'a>,
    value: &'a UnsafeCell<T>,
}

impl<T> Deref for ShmReadGuard<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: the lock is held at least shared until this guard is dropped.
        unsafe { &*self.value.get() }
    }
}

/// A value in shared memory protected by a PostgreSQL spinlock (`slock_t`). Only a guard gives access.
#[repr(C)]
pub struct SpinLock<T> {
    lock: UnsafeCell<slock_t>,
    value: UnsafeCell<T>,
}

impl<T> core::fmt::Debug for SpinLock<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("SpinLock")
    }
}

impl<T> SpinLock<T> {
    /// Makes the spinlock ready to use and lets `fill` change the value.
    ///
    /// # Safety
    /// `at` must point to writable memory that no other process uses yet and that holds a valid `T`.
    pub unsafe fn init(at: *mut Self, fill: impl FnOnce(&mut T)) {
        // SAFETY: the caller passes memory of its own.
        unsafe {
            crate::pg::externs::sift_cf2_rt_spin_init((&raw mut (*at).lock).cast());
            fill(&mut *(*at).value.get());
        }
    }

    /// Spins until this process holds the lock.
    #[inline]
    pub fn lock(&self) -> SpinGuard<'_, T> {
        // SAFETY: `self` was initialized with `SpinLock::init`.
        unsafe { crate::pg::externs::sift_shm_host_spin_lock(self.lock.get().cast()) };
        SpinGuard { lock: &self.lock, value: &self.value, _no_send: PhantomData }
    }
}

/// The value of a [`SpinLock`] while this process holds it.
#[derive(Debug)]
pub struct SpinGuard<'a, T> {
    lock: &'a UnsafeCell<slock_t>,
    value: &'a UnsafeCell<T>,
    _no_send: PhantomData<*mut ()>,
}

impl<T> Drop for SpinGuard<'_, T> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: this guard was created by `SpinLock::lock`, which acquired the spinlock.
        unsafe { crate::pg::externs::sift_shm_host_spin_unlock(self.lock.get().cast()) };
    }
}

impl<T> Deref for SpinGuard<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: the spinlock is held until this guard is dropped.
        unsafe { &*self.value.get() }
    }
}

impl<T> DerefMut for SpinGuard<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the spinlock is held exclusively until this guard is dropped.
        unsafe { &mut *self.value.get() }
    }
}

/// A value that starts at a cache line of its own, so that processes do not slow each other down.
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CacheLine<T>(pub T);

impl<T> Deref for CacheLine<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

/// Waits for a lock that has no [`ShmLock`] of its own yet.
///
/// # Safety
/// `lock` is an initialized lock in shared memory. PostgreSQL raises an error when this process holds 200 locks.
#[inline]
pub unsafe fn sift_shm_host_lwlock_acq(lock: *mut sift_pg_sys::pg::LWLock, exclusive: bool) {
    let mode = if exclusive { LWLockMode::LW_EXCLUSIVE } else { LWLockMode::LW_SHARED };
    // SAFETY: the caller passes an initialized lock.
    unsafe { LWLockAcquire(lock.cast(), mode) };
}

/// # Safety
/// This process holds `lock`.
#[inline]
pub unsafe fn sift_shm_host_lwlock_rel(lock: *mut sift_pg_sys::pg::LWLock) {
    // SAFETY: the caller holds the lock.
    unsafe { LWLockRelease(lock.cast()) };
}
