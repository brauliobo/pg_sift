//! `sift-pg-table`: the table access method, columnar AM glue, column API, row packing and locking,
//! Format 2 column deltas and table engines, and their PostgreSQL leaves.
pub use sift_pg_base::{abi, c, ffi_catch_or, ffi_guard, guard, pg};
#[cfg(feature = "host-pg")]
pub mod am;
#[cfg(feature = "host-pg")]
pub mod cd;
pub mod col;
#[cfg(feature = "host-pg")]
pub mod col_am;
pub mod col_delta_abi;
pub mod common;
#[cfg(feature = "host-pg")]
pub mod f2;
pub mod ffi_exports;
#[cfg(feature = "host-pg")]
pub mod host;
pub mod host_helpers;
#[cfg(feature = "host-pg")]
pub mod leaf;
#[cfg(feature = "host-pg")]
pub mod lock;
#[cfg(feature = "host-pg")]
pub mod row;
#[cfg(feature = "host-pg")]
pub mod rows;
pub mod types;
pub mod views;
pub use ffi_exports as compat;
mod host_callbacks;
#[cfg(feature = "host-pg")]
macro_rules! pg_safe_fns {
    ($($(#[$meta:meta])* $vis:vis $name:ident$(<$($lt:lifetime),* $(,)? $($g:ident $(: $b:path)?),* $(,)?>)?($($params:tt)*) $(-> $ret:ty)? => $body:expr;)*) => {$(
        $(#[$meta])*
        #[inline]
        #[allow(unused_unsafe, unused_braces)]
        $vis fn $name$(<$($lt,)* $($g $(: $b)?),*>)?($($params)*) $(-> $ret)? {
            unsafe { $body }
        }
    )*};
}
#[cfg(feature = "host-pg")]
pub(crate) use pg_safe_fns;
