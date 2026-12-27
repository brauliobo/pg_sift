#[cfg(feature = "host-pg")]
pub mod aggregate;
#[cfg(feature = "host-pg")]
pub mod bridge;
#[cfg(feature = "host-pg")]
pub mod hybrid;
#[cfg(feature = "host-pg")]
pub mod leaf;
#[cfg(feature = "host-pg")]
pub mod runtime;

use core::ffi::c_void;

#[inline]
pub fn p2u(p: *const c_void) -> u64 {
    p as usize as u64
}

#[inline]
pub fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}
