//! Format 2 analytical aggregation.
#![cfg(feature = "host-pg")]
macro_rules! return_on_error {
    ($err:expr $(, $value:expr)?) => {
        if $crate::common::err_failed($err) {
            return $($value)?;
        }
    };
}
pub(crate) use sift_pg_base::guard;
pub mod abi_readers;
pub mod common;
pub mod consts;
pub mod host;
use host::host;
mod host_callbacks;
pub mod leaf;
pub mod map;
pub mod map_helpers;
pub mod ops_vtables;
pub mod preagg;
pub mod proj;
pub mod scan;
pub mod sink;
pub mod source;
pub mod stats;
pub mod two;
pub mod views;
