//! Rust-side dispatcher for slimmed `agg_plan_pg_e.c` ops (`400..=409`).
#![cfg(feature = "host-pg")]

mod ops_core;
mod ops_gen;
mod ops_hyb;
mod ops_pb;
mod ops_s1;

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
    match op {
        400..=406 => ops_core::handle(op, a),
        407 => {
            if ops_gen::handle(a)? {
                return Ok(true);
            }
            ops_s1::handle(op, a)
        }
        408 => {
            if ops_s1::handle(op, a)? {
                return Ok(true);
            }
            ops_hyb::handle(a)
        }
        409 => ops_pb::handle(a),
        _ => Ok(false),
    }
}
