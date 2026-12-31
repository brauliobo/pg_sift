//! Moves the report of a PostgreSQL error between `ErrorData` and [`HostReport`].

use core::{
    ffi::{CStr, c_char},
    ptr::NonNull,
};
use std::ffi::CString;

use sift_abi::{HostMemCtx, PgErrorData, SiftErrBuf};
use sift_host::HostReport;

use crate::{
    abi::externs::MemoryContextDelete,
    sys::pg::{ERROR, ErrorData},
};

unsafe extern "C" {
    fn sift_pg_attach_report(err: *mut SiftErrBuf, report: *const PgErrorData, parent: *mut HostMemCtx);
}

macro_rules! report_fields {
    (plain: $($plain:ident)*; texts: $($text:ident)*) => {
        /// Reads the report that an error buffer gave away and frees the memory that PostgreSQL has for it.
        ///
        /// # Safety
        /// `data` is a live report that nothing else owns.
        pub(crate) unsafe fn take(data: NonNull<PgErrorData>) -> HostReport {
            // SAFETY: the caller upholds the same contract, the texts of a report are null or C strings, and deleting the context
            // that holds only the report runs no callback, so it cannot raise.
            unsafe {
                let read = |text: *const c_char| (!text.is_null()).then(|| CStr::from_ptr(text).to_owned());
                let from = data.cast::<ErrorData>().as_ref();
                let report = HostReport { $($plain: from.$plain,)* $($text: read(from.$text),)* };
                MemoryContextDelete(from.assoc_context.cast());
                report
            }
        }

        /// The fields of `report` as PostgreSQL has them, which borrow its texts.
        fn view(report: &HostReport) -> ErrorData {
            let text = |text: &Option<CString>| text.as_ref().map_or(core::ptr::null(), |text| text.as_ptr()).cast_mut();
            ErrorData {
                elevel: ERROR as _,
                assoc_context: core::ptr::null_mut(),
                $($plain: report.$plain,)*
                $($text: text(&report.$text),)*
            }
        }
    };
}

report_fields! {
    plain: output_to_server output_to_client hide_stmt hide_ctx lineno sqlerrcode cursorpos internalpos saved_errno;
    texts: filename funcname domain context_domain message detail detail_log hint context backtrace message_id
        schema_name table_name column_name datatype_name constraint_name internalquery
}

/// Gives `buf` a copy of `report` in `parent`, or in the context of the running entry without one.
///
/// # Safety
/// `parent` outlives the error. The call ends the process on a thread that is not the one of the backend.
pub(crate) unsafe fn attach(buf: &mut SiftErrBuf, report: &HostReport, parent: Option<NonNull<HostMemCtx>>) {
    let data = view(report);
    let parent = parent.map_or(core::ptr::null_mut(), NonNull::as_ptr);
    // SAFETY: C copies the fields, and the caller upholds the rest of the contract.
    unsafe { sift_pg_attach_report(buf, (&raw const data).cast(), parent) }
}
