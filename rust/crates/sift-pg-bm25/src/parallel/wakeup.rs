#[cfg(feature = "host-pg")]
pub(super) use host::SharedWakeup as Wakeup;
#[cfg(not(feature = "host-pg"))]
pub(super) use host::ThreadWakeup as Wakeup;

#[cfg(feature = "host-pg")]
mod host {
    use core::cell::UnsafeCell;
    use sift_host::SiftError;
    use sift_pg_base::pg::guard;
    use sift_pg_sys::pg;

    /// Wakes the participants that wait for a change of the shared state.
    #[repr(transparent)]
    #[derive(Debug)]
    pub(in super::super) struct SharedWakeup(UnsafeCell<pg::ConditionVariable>);

    impl SharedWakeup {
        pub(in super::super) fn new() -> Self {
            let mut variable = pg::ConditionVariable { mutex: 0, wakeup: pg::proclist_head { head: 0, tail: 0 } };
            // SAFETY: the variable is ours and holds no address of itself.
            unsafe { pg::ConditionVariableInit(&raw mut variable) };
            Self(UnsafeCell::new(variable))
        }

        pub(in super::super) fn notify(&self) {
            // SAFETY: the variable locks itself, and the call raises no error.
            unsafe { pg::ConditionVariableBroadcast(self.0.get()) };
        }

        /// Sleeps until `ready` has a value.
        pub(in super::super) fn wait_for<T: Copy>(&self, ready: impl Fn() -> Option<T>) -> Result<T, SiftError> {
            if let Some(value) = ready() {
                return Ok(value);
            }
            // SAFETY: the variable locks itself; an error leaves the sleep to the abort of the transaction.
            Ok(guard(|| unsafe {
                pg::ConditionVariablePrepareToSleep(self.0.get());
                loop {
                    if let Some(value) = ready() {
                        pg::ConditionVariableCancelSleep();
                        return value;
                    }
                    pg::ConditionVariableSleep(self.0.get(), pg::WAIT_EVENT_PARALLEL_FINISH as _);
                }
            })?)
        }
    }
}

/// The participants are threads of one process.
#[cfg(not(feature = "host-pg"))]
mod host {
    use sift_host::SiftError;
    use std::sync::{Condvar, Mutex, PoisonError};

    #[derive(Debug, Default)]
    pub(in super::super) struct ThreadWakeup(Mutex<()>, Condvar);

    impl ThreadWakeup {
        pub(in super::super) fn new() -> Self {
            Self::default()
        }

        pub(in super::super) fn notify(&self) {
            drop(self.0.lock().unwrap_or_else(PoisonError::into_inner));
            self.1.notify_all();
        }

        pub(in super::super) fn wait_for<T: Copy>(&self, ready: impl Fn() -> Option<T>) -> Result<T, SiftError> {
            let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(value) = ready() {
                    return Ok(value);
                }
                held = self.1.wait(held).unwrap_or_else(PoisonError::into_inner);
            }
        }
    }
}
