//! Rust-side dispatcher for slimmed `agg_plan_pg_d.c` ops (`300..=306`).
#![cfg(feature = "host-pg")]

mod ops_a;
mod ops_b;
mod ops_c;

use core::ffi::c_void;
use sift_host::SiftError;

use super::ap_host::SiftApArgs;

#[inline]
pub(super) fn p2u(p: *const c_void) -> u64 {
    p as usize as u64
}

#[inline]
pub(super) fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}

pub(crate) fn handle(op: u32, a: &mut SiftApArgs) -> Result<bool, SiftError> {
    if ops_c::handle(op, a)? {
        return Ok(true);
    }
    match op {
        300..=303 => ops_a::handle(op, a),
        304..=306 => ops_b::handle(op, a),
        _ => Ok(false),
    }
}
