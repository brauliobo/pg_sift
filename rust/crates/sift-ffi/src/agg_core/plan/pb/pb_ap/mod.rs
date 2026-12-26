//! Unified `ap_host` backend replacing `src/host_pg/plan_bridge_pg{,_cte,_ext,_jstar,_scope,_sift}.c`
//! (5,352 C LOC) for `flip6_planner::pb`.

#![allow(dead_code)]

use core::ffi::c_void;

use sift_host::SiftError;

use super::SiftPbLeafArgs;
use crate::agg_plan_ffi::ap_host::{SiftApArgs, ap_op, try_fn};

mod core_ops;
mod cte_gsets;
mod jstar_fuse;
mod query;
mod sift_range;
mod win_scope;

unsafe extern "C" {
    pub(super) fn sift_ap_pb_cb(idx: u32) -> *mut c_void;
}

#[inline]
pub(super) fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}

#[inline]
pub(super) fn p2u(p: *const c_void) -> u64 {
    p as usize as u64
}

#[inline]
pub(super) fn tfn(sig: u32, f: *mut c_void, args: &[u64]) -> Result<u64, SiftError> {
    Ok(try_fn(sig, f, args)?[0])
}

#[inline]
pub(super) fn pb_cb(idx: u32) -> *mut c_void {
    // SAFETY: `sift_ap_pb_cb` returns static C callback pointers from a fixed table.
    unsafe { sift_ap_pb_cb(idx) }
}

#[inline]
pub(super) fn op_d(sub: u64, k: u64, mut a: SiftApArgs) -> Result<SiftApArgs, SiftError> {
    a.u[0] = sub;
    a.u[1] = k;
    ap_op(306, &mut a)?;
    Ok(a)
}

#[inline]
pub(super) fn op_e(sub: u64, k: u64, mut a: SiftApArgs) -> Result<SiftApArgs, SiftError> {
    a.u[0] = sub;
    a.u[1] = k;
    ap_op(409, &mut a)?;
    Ok(a)
}

/// Pure non-throwing query dispatcher (`PBQ_*`, ops 1..63).
pub(crate) fn pb_query_ap(op: u32, a: &mut SiftPbLeafArgs) -> u64 {
    query::dispatch(op, a)
}

/// Throwing PG leaf dispatcher (`PBO_*`, ops 1..10, 1001..1027).
pub(crate) fn pb_op_ap(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match op {
        1..=10 | 1001..=1011 | 1013..=1020 => core_ops::dispatch(op, a),
        1012 | 1025 => sift_range::dispatch(op, a),
        1021 | 1022 => cte_gsets::dispatch(op, a),
        1023 | 1024 => jstar_fuse::dispatch(op, a),
        1026 | 1027 => win_scope::dispatch(op, a),
        _ => Ok(()),
    }
}
