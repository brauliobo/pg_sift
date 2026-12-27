use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

macro_rules! pg_call {
    ($name:ident($($arg:ident: $ty:ty),*) => $ffi:ident) => {
        #[inline]
        pub fn $name($($arg:$ty),*) -> Result<(),SiftError> {
            crate::guard::host_try(|err| unsafe { $ffi($($arg,)* err) })
        }
    };
    ($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty => $ffi:ident) => {
        #[inline]
        pub fn $name($($arg:$ty),*) -> Result<$ret,SiftError> {
            let mut value = <$ret>::default();
            crate::guard::host_try(|err| unsafe { $ffi($($arg,)* &mut value,err) })?;
            Ok(value)
        }
    };
    ($name:ident($($arg:ident: $ty:ty),*) -> $ret:ident { $($field:ident: $ft:ty),+ } => $ffi:ident) => {
        #[derive(Debug, Default)]
        pub struct $ret { $(pub $field:$ft),+ }
        #[inline]
        pub fn $name($($arg:$ty),*) -> Result<$ret,SiftError> {
            let mut value = $ret::default();
            crate::guard::host_try(|err| unsafe { $ffi($($arg,)* $(&mut value.$field,)+ err) })?;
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
