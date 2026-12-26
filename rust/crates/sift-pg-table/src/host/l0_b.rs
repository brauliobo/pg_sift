//! Calls from the table code into the l0 layer.

#[cfg(feature = "host-pg")]
use core::ffi::{c_int, c_void};

use super::host;

host_table! {
l0_b L0BHost;
#[cfg(feature = "host-pg")]
rs_safe fn st_ndels_mut(st: *mut c_void) -> *mut c_int;
}
