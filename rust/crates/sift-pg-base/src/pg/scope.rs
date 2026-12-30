use sift_host::SiftError;

use super::{BufferLock, externs, pg_try_call};

#[derive(Debug)]
pub struct BufferPin(i32, core::marker::PhantomData<*mut ()>);

impl BufferPin {
    /// SAFETY: transfer one unlocked, valid pin held by this backend. Do not
    /// acquire another lock on this buffer or change owners during the scope.
    pub unsafe fn with_pin<R>(buffer: i32, body: impl FnOnce(&mut Self) -> R) -> R {
        body(&mut Self(buffer, core::marker::PhantomData))
    }

    pub fn id(&self) -> i32 {
        self.0
    }

    pub fn with_lock<R>(&mut self, mode: BufferLock, body: impl FnOnce(&Self) -> R) -> Result<R, SiftError> {
        struct Locked<'a>(&'a BufferPin);
        impl Drop for Locked<'_> {
            fn drop(&mut self) {
                // SAFETY: the pin outlives the acquired lock.
                unsafe { externs::sift_pg_lock_buffer(self.0.id(), BufferLock::UNLOCK.as_raw()) }
            }
        }
        if mode == BufferLock::UNLOCK {
            return Err(SiftError::invalid("expected a buffer content lock"));
        }
        let id = self.id();
        // SAFETY: the exclusive borrow prevents recursive locking through the pin.
        unsafe { pg_try_call(|| externs::sift_pg_lock_buffer(id, mode.as_raw())) }?;
        let locked = Locked(self);
        Ok(body(locked.0))
    }
}

impl Drop for BufferPin {
    fn drop(&mut self) {
        // SAFETY: the transferred pin is unlocked when its scope ends.
        unsafe { externs::ReleaseBuffer(self.id()) }
    }
}
