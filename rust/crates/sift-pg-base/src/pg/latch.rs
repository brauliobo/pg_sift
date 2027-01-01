//! The latch of a process: how one process sleeps until another wakes it.
//!
//! A wait can end early, so check the condition, wait, and check it again.

use core::ffi::{CStr, c_int};
use core::time::Duration;

use sift_pg_sys::pg;

use super::{PgError, check_interrupts, guard};

use crate::abi::agg_types::ESRCH;

/// Why a wait ended.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Wake {
    Set,
    Timeout,
}

/// What `pg_stat_activity` shows during a wait.
#[derive(Copy, Clone, Debug)]
pub struct WaitEvent(u32);

impl WaitEvent {
    pub const EXTENSION: Self = Self(pg::PG_WAIT_EXTENSION);

    /// The event of this name, which the server creates at the first use.
    pub fn named(name: &CStr) -> Result<Self, PgError> {
        // SAFETY: the server copies the name.
        guard(|| unsafe { pg::WaitEventExtensionNew(name.as_ptr()) }).map(Self)
    }

    /// An event that C created.
    pub const fn from_raw(event: u32) -> Self {
        Self(event)
    }
}

/// Waits for the latch of this process, resets it, and handles interrupts. Without a limit it waits until it is woken.
pub fn wait(limit: Option<Duration>, event: WaitEvent) -> Result<Wake, PgError> {
    let wake = wait_uninterrupted(limit, event)?;
    check_interrupts()?;
    Ok(wake)
}

/// A [`wait`] that leaves interrupts pending, for a caller that first has to finish or undo something.
pub fn wait_uninterrupted(limit: Option<Duration>, event: WaitEvent) -> Result<Wake, PgError> {
    let (timed, millis) = match limit {
        Some(limit) => (pg::WL_TIMEOUT, c_int::try_from(limit.as_millis()).unwrap_or(c_int::MAX)),
        None => (0, -1),
    };
    let events = guard(|| {
        // SAFETY: `MyLatch` is the latch of this process while it runs.
        unsafe {
            let events = pg::WL_LATCH_SET | pg::WL_EXIT_ON_PM_DEATH | timed;
            let events = pg::WaitLatch(pg::MyLatch, events, millis.into(), event.0);
            pg::ResetLatch(pg::MyLatch);
            events
        }
    })?;
    Ok(if events & pg::WL_LATCH_SET != 0 { Wake::Set } else { Wake::Timeout })
}

/// The place of a process in the shared memory of the server. Plain data, which shared memory can hold.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ProcNumber(i32);

impl ProcNumber {
    pub const NONE: Self = Self(-1);

    pub fn me() -> Self {
        // SAFETY: a process sets its number once, when it starts.
        Self(unsafe { pg::MyProcNumber })
    }

    pub const fn from_raw(number: i32) -> Self {
        Self(number)
    }

    pub const fn to_raw(self) -> i32 {
        self.0
    }

    /// Sets the latch of the process that has this number now: another than before, or none, once that one has ended.
    pub fn wake(self) {
        let Ok(index) = usize::try_from(self.0) else { return };
        // SAFETY: the processes are an array of `allProcCount` that stays until the server stops, each with its latch.
        unsafe {
            if let Some(all) = pg::ProcGlobal.as_ref()
                && index < all.allProcCount as usize
            {
                pg::SetLatch(&raw mut (*all.allProcs.add(index)).procLatch);
            }
        }
    }
}

/// A process of this server that others may wake. Plain data, which shared memory can hold; zero bytes are no process.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Process {
    id: i32,
    number: ProcNumber,
}

impl Process {
    pub const NONE: Self = Self { id: 0, number: ProcNumber(0) };

    pub fn me() -> Self {
        // SAFETY: a process sets its id once, when it starts.
        Self { id: unsafe { pg::MyProcPid }, number: ProcNumber::me() }
    }

    pub fn is_alive(self) -> bool {
        // SAFETY: signal 0 only asks whether the process is there.
        self.id > 0
            && (unsafe { super::externs::kill(self.id, 0) } == 0
                || std::io::Error::last_os_error().raw_os_error() != Some(ESRCH))
    }

    pub fn wake(self) {
        if self.id > 0 {
            self.number.wake();
        }
    }
}

/// Whether this process was told to end.
pub fn is_ending() -> bool {
    // SAFETY: a flag that a signal handler of this thread sets.
    unsafe { (&raw const pg::ProcDiePending).read_volatile() != 0 }
}

/// Whether the statement of this session was cancelled, or its process told to end.
pub fn is_cancelled() -> bool {
    // SAFETY: as in `is_ending`.
    is_ending() || unsafe { (&raw const pg::QueryCancelPending).read_volatile() != 0 }
}
