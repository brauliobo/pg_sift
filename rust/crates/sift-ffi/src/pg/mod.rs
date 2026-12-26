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

/// Returns PG-version-portable `(INNER_VAR, OUTER_VAR, INDEX_VAR)` as `u32`s
/// (`-1/-2/-3` as `u32` on PG 17+; `65000/65001/65002` on PG 16).
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn pg_special_vars() -> (u32, u32, u32) {
    crate::r3_apv_ffi::s1_host::s1_special_vars().unwrap_or((
        (-1i32) as u32,
        (-2i32) as u32,
        (-3i32) as u32,
    ))
}
