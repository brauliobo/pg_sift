#![allow(dead_code)]
#[cfg(feature = "host-pg")]
pub mod cte_gsets;
#[cfg(feature = "host-pg")]
pub mod jstar_fuse;
#[cfg(feature = "host-pg")]
pub mod query;
#[cfg(feature = "host-pg")]
pub mod run;
#[cfg(feature = "host-pg")]
pub mod sift_range;
#[cfg(feature = "host-pg")]
pub mod win_scope;
use crate::plan::host::client::SiftApArgs;
use crate::plan::host::exec::bridge;
use crate::plan::host::operations;
use core::ffi::c_void;
use sift_host::SiftError;
unsafe extern "C" {
    pub fn sift_ap_pb_cb(idx: u32) -> *mut c_void;
}
#[inline]
pub fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}
pub use crate::pg::p2u;
#[inline]
pub fn pb_cb(idx: u32) -> *mut c_void {
    unsafe { sift_ap_pb_cb(idx) }
}
#[inline]
pub fn op_d(sub: u64, k: u64, mut a: SiftApArgs) -> Result<SiftApArgs, SiftError> {
    a.u[0] = sub;
    a.u[1] = k;
    operations::plan_hooks(&mut a)?;
    Ok(a)
}
