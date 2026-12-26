//! Canonical PostgreSQL FFI leaf declarations and safe wrappers.
//!
//! Centralizes direct PostgreSQL `extern "C"` leaf declarations (`externs`),
//! `MemoryContext` switching/lifecycle helpers (`mcxt`), and `SIFT_HOST_TRY`
//! error/interrupt wrappers (`error`).

pub mod error;
#[cfg(feature = "host-pg")]
pub mod externs;
#[cfg(feature = "host-pg")]
pub mod mcxt;

pub use error::{check_interrupts, err_from_buf, pg_try};
#[cfg(feature = "host-pg")]
pub use mcxt::{PgMcxtGuard, mcxt_current, mcxt_switch};
