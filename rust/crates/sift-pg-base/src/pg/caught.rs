use core::ffi::CStr;
use core::ptr::{self, NonNull};
use std::ffi::CString;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::{HostReport, SiftError, SiftErrorKind, SqlState};
use sift_pg_sys::pg;

use super::{RelFields as _, externs::sift_pg_raise_status, frame::CSiftFfiFrame, guard, report::attach};
use crate::{guard::err_from_buf, kept};

unsafe extern "C-unwind" {
    fn sift_status_report(rel: *const HostRel, status: SiftStatus, err: *mut SiftErrBuf) -> SiftStatus;
}

/// An error on its way to PostgreSQL: one caught by [`guard`](super::guard()), or one made in Rust.
///
/// A caught error is raised again with every field it had. After an error, PostgreSQL state is only
/// safe to use again once the transaction or a subtransaction has been rolled back, so pass it on.
#[must_use = "a dropped PostgreSQL error leaves the transaction in a failed state"]
#[derive(Debug)]
pub struct PgError(SiftError);

impl From<SiftError> for PgError {
    fn from(error: SiftError) -> Self {
        Self(error)
    }
}

impl From<PgError> for SiftError {
    fn from(error: PgError) -> Self {
        error.0
    }
}

/// Fails while this thread keeps the panic of a callback that could not report it. An error of PostgreSQL stays.
#[inline]
pub(super) fn fail_with_kept_panic(result: Result<(), PgError>) -> Result<(), PgError> {
    let status = match &result {
        Ok(()) => SiftStatus::Ok,
        Err(PgError(error)) if error.report().is_some() => return result,
        Err(PgError(error)) => error.status(),
    };
    if kept::settle(status, None) == status { result } else { Err(kept_panic(status)) }
}

#[cold]
fn kept_panic(status: SiftStatus) -> PgError {
    let mut buf = SiftErrBuf::zero();
    let status = kept::settle(status, Some(&mut buf));
    err_from_buf(status, &buf).into()
}

/// The report that PostgreSQL makes of `error`, for `rel` or else for the relation of the running entry.
fn report_of(error: &SiftError, rel: Option<&HostRel>) -> Option<HostReport> {
    let mut buf = SiftErrBuf::zero();
    error.write_text_to_buf(&mut buf);
    // SAFETY: C raises the error of the buffer, catches it and leaves its report there.
    let status = unsafe { sift_status_report(rel.map_or(ptr::null(), ptr::from_ref), error.status(), &raw mut buf) };
    err_from_buf(status, &buf).into_report()
}

/// Names the damaged relation in an error where it is known.
pub trait OnRelation {
    /// Completes a report of damage with the name, the SQLSTATE and the hint for `rel`, on the thread of the backend.
    ///
    /// Other errors, and those that already have the report of PostgreSQL, stay: the innermost relation is the one named.
    /// `None` changes nothing.
    #[must_use = "the error still has to be returned"]
    fn on_relation<'a>(self, rel: impl Into<Option<&'a HostRel>>) -> Self;
}

impl<T, E: From<SiftError> + Into<SiftError>> OnRelation for Result<T, E> {
    #[inline]
    fn on_relation<'a>(self, rel: impl Into<Option<&'a HostRel>>) -> Self {
        self.map_err(|error| match rel.into() {
            Some(rel) => name_relation(error.into(), rel).into(),
            None => error,
        })
    }
}

#[cold]
#[inline(never)]
fn name_relation(error: SiftError, rel: &HostRel) -> SiftError {
    let is_damage = matches!(error.kind(), SiftErrorKind::CorruptIndex { .. } | SiftErrorKind::CorruptData { .. });
    if !is_damage || error.report().is_some() {
        return error;
    }
    match report_of(&error, Some(rel)) {
        Some(report) => error.with_report(report),
        None => error,
    }
}

impl PgError {
    pub fn new(state: SqlState, message: impl Into<String>) -> Self {
        SiftError::host_sqlstate(state.0 as u32, message).into()
    }

    /// Replaces the detail.
    #[cold]
    pub fn detail(self, detail: impl AsRef<str>) -> Self {
        Self(self.0.with_detail(detail.as_ref()))
    }

    /// Replaces the hint.
    #[cold]
    pub fn hint(self, hint: impl AsRef<str>) -> Self {
        Self(self.0.with_hint(hint.as_ref()))
    }

    /// Adds a line below the context that the error already has.
    #[cold]
    pub fn context(self, context: impl AsRef<str>) -> Self {
        self.edit(|report| report.add_context(context.as_ref()))
    }

    /// Adds a line above the context that the error already has, for a place inside those that it names.
    #[cold]
    pub fn inner_context(self, context: impl AsRef<str>) -> Self {
        self.edit(|report| report.add_inner_context(context.as_ref()))
    }

    /// Completes the report here, with what the error contexts of PostgreSQL add now. A caught error has them already.
    #[cold]
    pub fn in_current_context(self) -> Self {
        if self.report().is_some() { self } else { self.edit(|_| ()) }
    }

    /// Names the constraint of `table` that the error is about. The detail is in the encoding of the database.
    #[cold]
    pub fn of_constraint(self, table: &HostRel, name: &str, detail: Option<Vec<u8>>) -> Self {
        // SAFETY: the relation is open, so its row of pg_class is there. The name is null or a copy in the current context.
        let schema = guard(|| unsafe {
            let class = (*table.as_ptr().cast::<pg::RelationData>()).rd_rel;
            pg::get_namespace_name((*class).relnamespace)
        });
        let schema = match schema {
            Ok(name) => NonNull::new(name).map(|name| unsafe { CStr::from_ptr(name.as_ptr()) }.to_owned()),
            Err(error) => return error,
        };
        self.edit(|report| {
            (report.schema_name, report.table_name) = (schema, CString::new(table.name()).ok());
            report.constraint_name = CString::new(name).ok();
            report.detail = detail.and_then(|text| CString::new(text).ok());
        })
    }

    /// Edits the error as PostgreSQL reports it.
    fn edit(self, change: impl FnOnce(&mut HostReport)) -> Self {
        let report = self.report().cloned().or_else(|| report_of(&self.0, None));
        let Some(mut report) = report else { return self };
        change(&mut report);
        Self(self.0.with_report(report))
    }

    pub fn sqlstate(&self) -> SqlState {
        self.0.sqlstate()
    }

    /// The fields of a caught error, or `None` for an error made in Rust.
    pub fn report(&self) -> Option<&HostReport> {
        self.0.report()
    }

    /// Raises the error in PostgreSQL. `frame` names the relation that damage reports refer to.
    ///
    /// # Safety
    /// No frame between here and PostgreSQL may hold a value that needs `Drop`, and `frame` must be
    /// popped and initialized.
    #[cold]
    pub(super) unsafe fn raise(self, frame: *mut CSiftFfiFrame) -> ! {
        let mut buf = SiftErrBuf::zero();
        // SAFETY: the context of the caller is live, and the buffer is plain data that PostgreSQL copies before it jumps.
        unsafe {
            self.0.write_text_to_buf(&mut buf);
            if let Some(report) = self.report() {
                attach(&mut buf, report, NonNull::new((*frame).caller_cx));
            }
            let status = self.0.status();
            drop(self);
            sift_pg_raise_status(frame.cast(), status, &raw const buf)
        }
    }
}
