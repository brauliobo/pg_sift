//! Lightweight locks of PostgreSQL in shared memory. The data that such a lock orders lies in cells and atomics, so a missing lock is a wrong
//! answer and not undefined behaviour.

use core::cell::UnsafeCell;
use core::ffi::{CStr, c_void};

use super::externs::{sift_pg_tranche_new, sift_pg_tranche_register};
use crate::backend_cell::assert_backend_thread;
use sift_pg_sys::pg;

/// The name that a group of locks has in `pg_stat_activity`.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Tranche(i32);

impl Tranche {
    pub fn new(name: &'static CStr) -> Self {
        assert_backend_thread();
        // SAFETY: the name lives as long as the server, which keeps the pointer.
        Self(unsafe { sift_pg_tranche_new(name.as_ptr()) })
    }

    /// The tranche with an id that `new` gave, also to another backend.
    pub const fn from_id(id: i32) -> Self {
        Self(id)
    }

    /// Tells this backend the name of a tranche that another one has made.
    pub fn register(self, name: &'static CStr) {
        assert_backend_thread();
        // SAFETY: the name lives as long as the backend, which keeps the pointer.
        unsafe { sift_pg_tranche_register(self.0, name.as_ptr()) };
    }
}

#[derive(Debug)]
#[repr(transparent)]
pub struct LwLock(UnsafeCell<pg::LWLock>);

impl LwLock {
    /// The lock at `lock`, or `None` when that is null.
    ///
    /// # Safety
    /// Another pointer than null leads to an initialized lock that stays mapped for `'a`.
    #[inline]
    pub unsafe fn from_ptr<'a>(lock: *mut c_void) -> Option<&'a Self> {
        // SAFETY: the caller answers for the pointer, and the type has the layout of the lock.
        unsafe { lock.cast::<Self>().as_ref() }
    }

    /// Makes the lock ready and free. It belongs in the function that fills a new segment.
    pub fn init(&self, tranche: Tranche) {
        assert_backend_thread();
        // SAFETY: the cell is a whole lock that may be written.
        unsafe { pg::LWLockInitialize(self.0.get(), tranche.0) };
    }

    #[inline]
    pub fn share(&self) -> LwLockGuard<'_> {
        self.acquire(pg::LWLockMode::LW_SHARED)
    }

    #[inline]
    pub fn lock(&self) -> LwLockGuard<'_> {
        self.acquire(pg::LWLockMode::LW_EXCLUSIVE)
    }

    #[inline]
    fn acquire(&self, mode: pg::LWLockMode) -> LwLockGuard<'_> {
        assert_backend_thread();
        // SAFETY: the cell is a whole lock. The call raises an error only in a backend that holds 200 of these locks.
        unsafe { pg::LWLockAcquire(self.0.get(), mode) };
        LwLockGuard(self)
    }
}

/// The lock is free again when this goes. After an error of PostgreSQL that skips it, the end of the transaction frees the lock.
#[must_use]
#[derive(Debug)]
pub struct LwLockGuard<'a>(&'a LwLock);

impl Drop for LwLockGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: only `acquire` makes a guard, so this backend holds the lock.
        unsafe { pg::LWLockRelease(self.0.0.get()) };
    }
}
