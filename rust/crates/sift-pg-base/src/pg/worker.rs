//! Background worker processes: how one is started, and what it does first.

use core::ffi::{CStr, c_char, c_int};
use core::ptr::{self, NonNull};
use core::time::Duration;

use sift_host::{SiftError, SqlState};
use sift_pg_sys::pg::{self, BackgroundWorker, BackgroundWorkerHandle, BgWorkerStartTime, BgwHandleStatus};

use super::{PgError, guard};
use crate::cstr::cstr_bytes;
use crate::zero::FromZeros;

crate::from_zeros!(BackgroundWorker);

#[cfg(feature = "pg17")]
use pg::pqsignal as set_signal_handler;
#[cfg(not(feature = "pg17"))]
use pg::pqsignal_be as set_signal_handler;

const SIGHUP: c_int = 1;
const SIGTERM: c_int = 15;

/// Bytes at the end of `bgw_extra` that hold the build of the library which started the worker.
const BUILD_BYTES: usize = 16;
/// Bytes that a worker gets from the process that starts it.
pub const EXTRA_BYTES: usize = pg::BGW_EXTRALEN as usize - BUILD_BYTES;

/// When the server may start a worker.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum StartAt {
    /// Once reads are possible, also on a standby.
    Consistent,
    /// Once writes are possible.
    Recovered,
}

/// A worker process to start.
#[derive(Copy, Clone, Debug)]
pub struct WorkerSpec<'a> {
    /// The exported function of this library that the worker runs.
    pub entry: &'a CStr,
    /// What the list of processes shows, at most 95 bytes.
    pub name: &'a str,
    /// What `backend_type` shows, at most 95 bytes.
    pub kind: &'a str,
    /// Whether the worker connects to a database.
    pub database: bool,
    pub start: StartAt,
    /// How long after a failure the server starts it again. None: never.
    pub restart: Option<Duration>,
    pub arg: usize,
    /// At most [`EXTRA_BYTES`].
    pub extra: &'a [u8],
}

fn put(field: &mut [c_char], bytes: &[u8]) {
    let room = field.len() - 1;
    for (to, &from) in field[..room].iter_mut().zip(bytes) {
        *to = from as c_char;
    }
}

fn text(field: &[c_char]) -> &str {
    // SAFETY: the server ends each text of a worker with a zero, and `c_char` has the layout of `u8`.
    core::str::from_utf8(unsafe { cstr_bytes(field.as_ptr()) }).unwrap_or("")
}

fn library_build() -> &'static [u8] {
    // SAFETY: the build is a constant string of the library.
    unsafe { cstr_bytes(super::externs::sift_library_build()) }
}

impl WorkerSpec<'_> {
    fn entry(&self) -> Result<BackgroundWorker, PgError> {
        if self.extra.len() > EXTRA_BYTES {
            return Err(SiftError::invariant("the argument of a worker is too long").into());
        }
        let mut worker = BackgroundWorker::new_zeroed();
        put(&mut worker.bgw_name, self.name.as_bytes());
        put(&mut worker.bgw_type, self.kind.as_bytes());
        put(&mut worker.bgw_library_name, b"pg_sift");
        put(&mut worker.bgw_function_name, self.entry.to_bytes());
        put(&mut worker.bgw_extra, self.extra);
        put(&mut worker.bgw_extra[EXTRA_BYTES..], library_build());
        worker.bgw_flags = pg::BGWORKER_SHMEM_ACCESS;
        if self.database {
            worker.bgw_flags |= pg::BGWORKER_BACKEND_DATABASE_CONNECTION;
            #[cfg(feature = "pg19")]
            {
                worker.bgw_flags |= pg::BGWORKER_INTERRUPTIBLE;
            }
        }
        worker.bgw_start_time = match self.start {
            StartAt::Consistent => BgWorkerStartTime::BgWorkerStart_ConsistentState,
            StartAt::Recovered => BgWorkerStartTime::BgWorkerStart_RecoveryFinished,
        };
        worker.bgw_restart_time =
            self.restart.map_or(pg::BGW_NEVER_RESTART, |after| c_int::try_from(after.as_secs()).unwrap_or(c_int::MAX));
        worker.bgw_main_arg = self.arg;
        Ok(worker)
    }

    /// Lets the server start the worker with itself. Call it while the server loads the library.
    pub fn register(&self) -> Result<(), PgError> {
        let mut worker = self.entry()?;
        let worker = &raw mut worker;
        // SAFETY: the server copies the entry.
        guard(|| unsafe { pg::RegisterBackgroundWorker(worker) })
    }

    /// Starts the worker now. None: the server has no free worker process. The server wakes this process when the
    /// worker starts and when it ends.
    pub fn start(&self) -> Result<Option<WorkerHandle>, PgError> {
        let mut worker = self.entry()?;
        // SAFETY: a process sets its number once, when it starts.
        worker.bgw_notify_pid = unsafe { pg::MyProcPid };
        let worker = &raw mut worker;
        let handle = guard(|| {
            let mut handle = ptr::null_mut();
            // SAFETY: the server copies the entry. The handle is made in the context that lives as long as the process.
            unsafe {
                let context = pg::CurrentMemoryContext;
                pg::CurrentMemoryContext = pg::TopMemoryContext;
                let started = pg::RegisterDynamicBackgroundWorker(worker, &raw mut handle);
                pg::CurrentMemoryContext = context;
                if started { handle } else { ptr::null_mut() }
            }
        })?;
        Ok(NonNull::new(handle).map(WorkerHandle))
    }
}

/// A worker that this process started. Dropping it leaves the worker running.
#[derive(Debug)]
pub struct WorkerHandle(NonNull<BackgroundWorkerHandle>);

impl WorkerHandle {
    /// Waits until the worker runs, and returns its process id. None: it has already ended.
    pub fn wait_started(&self) -> Result<Option<i32>, PgError> {
        let mut pid = 0;
        let to = &raw mut pid;
        // SAFETY: the handle is live until this value is dropped.
        let status = guard(|| unsafe { pg::WaitForBackgroundWorkerStartup(self.0.as_ptr(), to) })?;
        Ok((status == BgwHandleStatus::BGWH_STARTED).then_some(pid))
    }

    /// Asks the worker to end.
    pub fn stop(&self) {
        // SAFETY: the handle is live, and the call raises no error.
        unsafe { pg::TerminateBackgroundWorker(self.0.as_ptr()) };
    }

    /// Waits until the worker has ended.
    pub fn wait_stopped(&self) -> Result<(), PgError> {
        // SAFETY: the handle is live until this value is dropped.
        guard(|| unsafe { pg::WaitForBackgroundWorkerShutdown(self.0.as_ptr()) }).map(drop)
    }
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        // SAFETY: the handle was allocated for this value alone.
        unsafe { pg::pfree(self.0.as_ptr().cast()) };
    }
}

/// This process, a worker. Its entry function calls [`Worker::enter`] first; when it returns, the worker ends.
#[derive(Copy, Clone)]
pub struct Worker(&'static BackgroundWorker);

impl core::fmt::Debug for Worker {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("Worker").field(&self.name()).finish()
    }
}

impl Worker {
    /// Takes over the signals of the process, and fails when another build of the library started it.
    pub fn enter() -> Result<Self, PgError> {
        // SAFETY: the server sets the entry of a worker before it calls the library, and keeps it.
        let entry = unsafe { pg::MyBgworkerEntry.as_ref() }
            .ok_or_else(|| SiftError::invariant("this process is not a background worker"))?;
        let started_by = text(&entry.bgw_extra[EXTRA_BYTES..]);
        let build = core::str::from_utf8(library_build()).unwrap_or("");
        if started_by != &build[..build.len().min(BUILD_BYTES - 1)] {
            return Err(other_build(build, started_by));
        }
        guard(|| {
            // SAFETY: both are handlers of the server for such a process.
            unsafe {
                set_signal_handler(SIGTERM, Some(pg::die));
                set_signal_handler(SIGHUP, Some(pg::SignalHandlerForConfigReload));
                pg::BackgroundWorkerUnblockSignals();
            }
        })?;
        Ok(Self(entry))
    }

    pub const fn arg(&self) -> usize {
        self.0.bgw_main_arg
    }

    pub fn extra(&self) -> [u8; EXTRA_BYTES] {
        core::array::from_fn(|at| self.0.bgw_extra[at] as u8)
    }

    pub fn name(&self) -> &'static str {
        text(&self.0.bgw_name)
    }

    pub fn kind(&self) -> &'static str {
        text(&self.0.bgw_type)
    }

    /// Connects to a database as the owner of the cluster. The spec of the worker must have said so.
    pub fn connect(&self, database: u32) -> Result<(), PgError> {
        // SAFETY: a worker process calls it, on its only thread.
        guard(|| unsafe { pg::BackgroundWorkerInitializeConnectionByOid(database, pg::InvalidOid, 0) })
    }
}

#[cold]
fn other_build(build: &str, started_by: &str) -> PgError {
    let started_by = if started_by.is_empty() { "(unknown)" } else { started_by };
    PgError::new(
        SqlState::new(b"55000"),
        format!("pg_sift build {build} of this worker differs from build {started_by} of the process that started it"),
    )
    .detail("The file of the pg_sift library was replaced while the server was running.")
    .hint("Restart PostgreSQL after installing or upgrading pg_sift.")
}
