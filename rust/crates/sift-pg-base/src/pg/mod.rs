//! Canonical PostgreSQL FFI leaf declarations and safe wrappers.
//!
//! Centralizes direct PostgreSQL `extern "C"` leaf declarations (`externs`),
//! `MemoryContext` switching/lifecycle helpers (`mcxt`), and `SIFT_HOST_TRY`
//! error/interrupt wrappers (`error`).

pub mod error;
#[cfg(feature = "host-pg")]
pub mod externs;
#[cfg(feature = "host-pg")]
pub mod frame;
#[cfg(feature = "host-pg")]
pub mod mcxt;
#[cfg(feature = "host-pg")]
pub mod server;

pub use error::{check_interrupts, err_from_buf, pg_try};
#[cfg(feature = "host-pg")]
pub use mcxt::{PgMcxtGuard, mcxt_current, mcxt_switch};

/// Returns PG-version-portable `(INNER_VAR, OUTER_VAR, INDEX_VAR)` as `u32`s
/// (`-1/-2/-3` as `u32` on PG 17+; `65000/65001/65002` on PG 16).
#[cfg(feature = "host-pg")]
#[inline]
pub fn pg_special_vars() -> (u32, u32, u32) {
    let mut a = crate::abi::sift_types::SiftApArgs::default();
    a.u[0] = 2;
    // SAFETY: `sift_ap_query` performs only non-throwing field/list/GUC reads.
    unsafe { externs::sift_ap_query(10, &mut a) };
    (a.u[6] as u32, (a.u[6] >> 32) as u32, a.u[7] as u32)
}
