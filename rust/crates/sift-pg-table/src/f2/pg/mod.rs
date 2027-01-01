use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
macro_rules! pg_try {
    ($($name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $body:expr;)*) => {
        $(
            #[inline]
            pub fn $name($($arg: $ty),*) -> Result<pg_try!(@ret $($ret)?), SiftError> {
                // SAFETY: caller passes valid PostgreSQL handles/pointers; `pg_try_call` catches PG ereports.
                unsafe { sift_pg_base::pg::pg_try_call(|| $body) }
            }
        )*
    };
    (@ret) => { () };
    (@ret $ret:ty) => { $ret };
}
macro_rules! pg_call {
    ($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),* $(,)?) => $ffi:ident) => {
        unsafe extern "C" {
            $(#[$attr])*
            pub fn $ffi($($arg: $ty,)* err: *mut SiftErrBuf) -> SiftStatus;
        }
        #[inline]
        pub fn $name($($arg: $ty),*) -> Result<(), SiftError> {
            unsafe { sift_pg_base::host_result!($ffi($($arg),*)) }
        }
    };
    ($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $ffi:ident) => {
        unsafe extern "C" {
            $(#[$attr])*
            pub fn $ffi($($arg: $ty,)* out_value: *mut $ret, err: *mut SiftErrBuf) -> SiftStatus;
        }
        #[inline]
        pub fn $name($($arg: $ty),*) -> Result<$ret, SiftError> {
            sift_pg_base::guard::host_out(<$ret>::default(), |output, err| unsafe {
                $ffi($($arg,)* output, err)
            })
        }
    };
    ($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ident { $($field:ident: $ft:ty),+ $(,)? } => $ffi:ident) => {
        unsafe extern "C" {
            $(#[$attr])*
            pub fn $ffi($($arg: $ty,)* $($field: *mut $ft,)+ err: *mut SiftErrBuf) -> SiftStatus;
        }
        #[derive(Debug, Default)]
        pub struct $ret { $(pub $field: $ft),+ }
        #[inline]
        pub fn $name($($arg: $ty),*) -> Result<$ret, SiftError> {
            let mut value = $ret::default();
            unsafe { sift_pg_base::host_result!($ffi($($arg,)* $(&raw mut value.$field),+)) }?;
            Ok(value)
        }
    };
}
mod catalog;
pub use catalog::*;
mod utility;
pub use utility::*;
mod transaction;
pub use transaction::*;
mod tuple;
pub use tuple::*;
mod index;
pub use index::*;
mod storage;
pub use storage::*;
mod scan;
pub use scan::*;
mod host;
pub use host::*;
