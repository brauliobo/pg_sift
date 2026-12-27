//! Canonical PostgreSQL FFI leaf declarations and safe wrappers.
//!
//! Centralizes direct PostgreSQL `extern "C"` leaf declarations (`externs`),
//! `MemoryContext` switching/lifecycle helpers (`mcxt`), and `SIFT_HOST_TRY`
//! error/interrupt wrappers (`error`).

pub mod error;
#[cfg(feature = "host-pg")]
pub mod externs;
pub mod float4;
#[cfg(feature = "host-pg")]
pub mod frame;
mod leaf;
#[cfg(feature = "host-pg")]
pub mod mcxt;
#[cfg(feature = "host-pg")]
pub mod server;

pub use error::{check_interrupts, err_from_buf, pg_try};
#[cfg(feature = "host-pg")]
pub use mcxt::{PgMcxtGuard, mcxt_current, mcxt_switch};

#[cfg(feature = "host-pg")]
#[inline]
pub fn pg_special_vars() -> (u32, u32, u32) {
    let pg = sift_pg_sys::pg_layout();
    (
        pg.inner_var as u32,
        pg.outer_var as u32,
        pg.index_var as u32,
    )
}
