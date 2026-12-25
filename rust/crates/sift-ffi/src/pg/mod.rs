//! Canonical PostgreSQL FFI leaf declarations and safe wrappers for `sift-ffi`.
//!
//! Centralizes direct PostgreSQL `extern "C"` leaf declarations (`externs`),
//! `MemoryContext` switching/lifecycle helpers (`mcxt`), and `SIFT_HOST_TRY`
//! error/interrupt wrappers (`error`).

#[allow(dead_code)]
pub(crate) mod error;
#[cfg(feature = "host-pg")]
#[allow(dead_code)]
pub(crate) mod externs;
#[cfg(feature = "host-pg")]
#[allow(dead_code)]
pub(crate) mod mcxt;

#[allow(unused_imports)]
pub(crate) use error::{check_interrupts, err_from_buf, pg_try};
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub(crate) use mcxt::{PgMcxtGuard, mcxt_current, mcxt_switch};
