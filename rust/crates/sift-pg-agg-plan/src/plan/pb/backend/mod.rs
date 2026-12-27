//! Unified `ap_host` backend replacing `src/host_pg/plan_bridge_pg{,_cte,_ext,_jstar,_scope,_sift}.c`
//! (5,352 C LOC) for `planner::pb`.
#![allow(dead_code)]

#[cfg(feature = "host-pg")]
pub mod core_ops;
#[cfg(feature = "host-pg")]
pub mod cte_gsets;
#[cfg(feature = "host-pg")]
pub mod jstar_fuse;
#[cfg(feature = "host-pg")]
pub mod query;
#[cfg(feature = "host-pg")]
pub mod sift_range;
#[cfg(feature = "host-pg")]
pub mod win_scope;

use crate::plan::host::operations;
use core::ffi::c_void;

use sift_host::SiftError;

use crate::plan::host::client::SiftApArgs;

unsafe extern "C" {
    pub fn sift_ap_pb_cb(idx: u32) -> *mut c_void;
}

#[inline]
pub fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}

#[inline]
pub fn p2u(p: *const c_void) -> u64 {
    p as usize as u64
}

#[inline]
pub fn pb_cb(idx: u32) -> *mut c_void {
    // SAFETY: `sift_ap_pb_cb` returns static C callback pointers from a fixed table.
    unsafe { sift_ap_pb_cb(idx) }
}

#[inline]
pub fn op_d(sub: u64, k: u64, mut a: SiftApArgs) -> Result<SiftApArgs, SiftError> {
    a.u[0] = sub;
    a.u[1] = k;
    operations::plan_hooks(&mut a)?;
    Ok(a)
}

#[inline]
pub fn op_e(sub: u64, k: u64, mut a: SiftApArgs) -> Result<SiftApArgs, SiftError> {
    a.u[0] = sub;
    a.u[1] = k;
    operations::bridge_exec(&mut a)?;
    Ok(a)
}
