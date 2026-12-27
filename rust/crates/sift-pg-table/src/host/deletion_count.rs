//! Calls from the table code into the l0 layer.

use core::ffi::{c_int, c_void};

host_table! {
l0_b L0BHost;
rs_safe fn st_ndels_mut(st: *mut c_void) -> *mut c_int;
}
