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
use crate::plan::host::exec::bridge;
use crate::plan::host::operations;
use crate::plan::host::operations::ApPlanHooks;
use core::ffi::c_void;
use sift_host::SiftError;
unsafe extern "C" {
    pub fn sift_ap_pb_cb(idx: u32) -> *mut c_void;
}
#[inline]
pub fn u2p(v: u64) -> *mut sift_abi::PgNode {
    core::ptr::with_exposed_provenance_mut(v as usize)
}
pub use crate::pg::p2u;
#[inline]
pub fn pb_cb(idx: u32) -> *mut sift_abi::PgNode {
    unsafe { sift_ap_pb_cb(idx).cast() }
}
#[inline]
pub fn op_d(sub: u64, k: u64, mut a: ApPlanHooks) -> Result<ApPlanHooks, SiftError> {
    a.action = sub;
    a.hook = k;
    operations::plan_hooks(&mut a)?;
    Ok(a)
}
