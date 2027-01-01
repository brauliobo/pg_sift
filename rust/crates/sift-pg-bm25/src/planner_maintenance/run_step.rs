use super::exports::call_void;
use super::maint::{SIFT_STEP_DONE, SIFT_STEP_FAILED};
use crate::bm25::{
    sift_damage_caught, sift_quarantine_stopped, sift_recycle, sift_subxact_must_rethrow, sift_subxact_rethrow,
    sift_wt_abort, sift_wt_begin,
};
use crate::text_index;
use core::ffi::{CStr, c_char, c_void};
use core::ptr::{self, NonNull};
use sift_abi::{HostRel, HostWriteTarget, PgErrorData, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_host::pg_consts::SIFT_SKIP_VACUUM;
use sift_pg_base::abi::consts::{SIFT_FORMAT_MAJOR, SIFT_WRITE_SHARED};
use sift_pg_base::pg::{LockMode, guard};
use sift_pg_sys::pg;

pub(super) type StepFn = unsafe extern "C" fn(*mut HostRel, *mut HostWriteTarget, *mut c_void);

unsafe extern "C" {
    fn bm25_pg_run_subxact(
        index: &HostRel,
        writer: *mut HostWriteTarget,
        callback: StepFn,
        arg: *mut c_void,
        result: *mut *mut PgErrorData,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn bm25_pg_record_failure(index: &HostRel, error: &PgErrorData, err: *mut SiftErrBuf) -> SiftStatus;
    fn bm25_pg_warn_failure(
        kind: *const c_char,
        name: *const c_char,
        index: Option<&HostRel>,
        error: &PgErrorData,
        damaged: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// The error that ended a step of maintenance, after what the step did was rolled back.
#[derive(Debug)]
pub(super) struct StepError(NonNull<PgErrorData>);

impl StepError {
    /// # Safety
    /// `error` must be a copy that nothing else frees.
    pub(super) const unsafe fn from_raw(error: NonNull<PgErrorData>) -> Self {
        Self(error)
    }

    const fn data(&self) -> &PgErrorData {
        // SAFETY: the copy lives until this owner frees it.
        unsafe { self.0.as_ref() }
    }

    /// Whether it reports damage. The index that it names is then not used any more.
    fn damaged(&self) -> Result<bool, SiftError> {
        // SAFETY: the error is live.
        Ok(guard(|| unsafe { sift_damage_caught(self.data()) })?)
    }

    fn warn(&self, kind: &CStr, name: &CStr, index: Option<&HostRel>, damaged: bool) -> Result<(), SiftError> {
        // SAFETY: C reads the names and the error.
        unsafe { host_status!(bm25_pg_warn_failure, kind.as_ptr(), name.as_ptr(), index, self.data(), damaged) }
    }

    /// Stores it in the metapage, which delays the next attempt.
    fn record(&self, index: &HostRel) -> Result<(), SiftError> {
        // SAFETY: C reads the error.
        unsafe { host_status!(bm25_pg_record_failure, index, self.data()) }
    }

    fn free(self) -> Result<(), SiftError> {
        // SAFETY: this owner has the only copy.
        Ok(guard(|| unsafe { pg::FreeErrorData(self.0.as_ptr().cast()) })?)
    }

    /// Reports a worker that failed, in transactions of their own.
    pub(super) fn report_worker(self, kind: &CStr, name: &CStr, oid: u32) -> Result<(), SiftError> {
        let damaged = self.damaged()?;
        in_transaction(|| {
            let index = text_index::try_open(oid, LockMode::ACCESS_SHARE)?;
            self.warn(kind, name, index.as_deref(), damaged)
        })?;
        if !damaged {
            in_transaction(|| {
                let Some(index) = text_index::try_open(oid, LockMode::ROW_EXCLUSIVE)? else { return Ok(()) };
                // SAFETY: the index is open.
                let format = guard(|| unsafe { crate::bm25::sift_meta_peek_format(index.as_ptr()) })?;
                if format.major == SIFT_FORMAT_MAJOR {
                    self.record(&index)?;
                }
                Ok(())
            })?;
        }
        self.free()
    }
}

pub(super) fn in_transaction<T>(body: impl FnOnce() -> Result<T, SiftError>) -> Result<T, SiftError> {
    // SAFETY: the function takes no pointers.
    guard(|| unsafe { super::pg_syms::bm25_pg_start_xact_cmd() })?;
    let done = body()?;
    // SAFETY: as above.
    guard(|| unsafe { pg::CommitTransactionCommand() })?;
    Ok(done)
}

unsafe extern "C" fn call_step<F: FnMut(&HostWriteTarget) -> Result<(), SiftError>>(
    index: *mut HostRel,
    writer: *mut HostWriteTarget,
    step: *mut c_void,
) {
    // SAFETY: `run_step` passes its closure, and the write is live while the step runs.
    unsafe { call_void(index.cast::<sift_abi::HostRel>().as_ref(), || (*step.cast::<F>())(&*writer)) }
}

/// Runs `step` in a subtransaction. After an error, the next step can still run: the error is a warning and
/// is stored in the index. With `propagate`, or when the backend must stop, it goes to the caller.
pub(super) fn run_step<F: FnMut(&HostWriteTarget) -> Result<(), SiftError>>(
    index: &HostRel,
    propagate: bool,
    mut step: F,
) -> Result<i32, SiftError> {
    // SAFETY: the function takes this closure.
    unsafe {
        run_step_callback(index, propagate, MaintenanceStep { callback: call_step::<F>, arg: (&raw mut step).cast() })
    }
}

/// # Safety
pub(super) struct MaintenanceStep {
    pub callback: StepFn,
    pub arg: *mut c_void,
}
pub(super) unsafe fn run_step_callback(
    index: &HostRel,
    propagate: bool,
    step: MaintenanceStep,
) -> Result<i32, SiftError> {
    let mut error = ptr::null_mut();
    // SAFETY: the index is open.
    let writer = guard(|| unsafe {
        sift_recycle(index.as_ptr());
        sift_wt_begin(index.as_ptr(), SIFT_WRITE_SHARED)
    })?;
    // SAFETY: the caller's.
    unsafe { host_status!(bm25_pg_run_subxact, index, writer, step.callback, step.arg, &raw mut error) }?;
    let Some(error) = NonNull::new(error).map(StepError) else { return Ok(SIFT_STEP_DONE) };
    // SAFETY: the step has ended, and the error is live.
    let rethrow = guard(|| unsafe {
        sift_wt_abort(writer);
        sift_subxact_must_rethrow(error.data())
    })?;
    let damaged = error.damaged()?;
    if propagate || rethrow {
        // SAFETY: the function takes over the error, and does not return.
        guard(|| unsafe { sift_subxact_rethrow(error.0.as_ptr()) })?;
        return Err(SiftError::invariant("an error of maintenance was lost"));
    }
    if damaged {
        // SAFETY: the index is open.
        guard(|| unsafe { sift_quarantine_stopped(index.as_ptr(), SIFT_SKIP_VACUUM) })?;
    } else {
        error.warn(c"sift", text_index::name(index), Some(index), false)?;
        error.record(index)?;
    }
    error.free()?;
    Ok(SIFT_STEP_FAILED)
}
