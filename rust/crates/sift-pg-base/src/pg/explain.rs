//! The properties that a node adds to `EXPLAIN`.
use core::ptr;
use std::ffi::CString;

use sift_abi::PgExplainState;
use sift_host::SiftError;
use sift_pg_sys::pg::{self, ExplainState};

use super::{PgError, guard};

/// A `&PgExplainState` is an `EXPLAIN` that runs while the reference lives.
pub trait ExplainFields {
    /// `EXPLAIN ANALYZE`.
    fn analyze(&self) -> bool;
    fn text(&self, label: &str, value: &str) -> Result<(), PgError>;
    fn integer(&self, label: &str, value: i64) -> Result<(), PgError>;
}

fn c_text(text: &str) -> Result<CString, PgError> {
    CString::new(text).map_err(|_| SiftError::invariant("a property of EXPLAIN holds a zero byte").into())
}

impl ExplainFields for PgExplainState {
    fn analyze(&self) -> bool {
        // SAFETY: the state is live.
        unsafe { (*self.as_ptr().cast::<ExplainState>()).analyze }
    }

    fn text(&self, label: &str, value: &str) -> Result<(), PgError> {
        let (label, value) = (c_text(label)?, c_text(value)?);
        // SAFETY: the state is live, and PostgreSQL copies the texts.
        guard(|| unsafe { pg::ExplainPropertyText(label.as_ptr(), value.as_ptr(), self.as_ptr().cast()) })
    }

    fn integer(&self, label: &str, value: i64) -> Result<(), PgError> {
        let label = c_text(label)?;
        // SAFETY: as above.
        guard(|| unsafe { pg::ExplainPropertyInteger(label.as_ptr(), ptr::null(), value, self.as_ptr().cast()) })
    }
}
