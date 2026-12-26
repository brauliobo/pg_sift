//! Rust-side dispatcher for slimmed `agg_plan_pg_e.c` ops (`400..=409`).

#[cfg(feature = "host-pg")]
pub(crate) mod aggregate;
#[cfg(feature = "host-pg")]
pub(crate) mod bridge;
#[cfg(feature = "host-pg")]
pub(crate) mod hybrid;
#[cfg(feature = "host-pg")]
pub(crate) mod leaf;
#[cfg(feature = "host-pg")]
pub(crate) mod runtime;

use core::ffi::c_void;
use sift_host::SiftError;

use crate::agg::plan::host::client::SiftApArgs;

#[inline]
pub(crate) fn p2u(p: *const c_void) -> u64 {
    p as usize as u64
}

#[inline]
pub(crate) fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}

pub(crate) fn handle(op: u32, a: &mut SiftApArgs) -> Result<bool, SiftError> {
    match op {
        400..=406 => runtime::handle(op, a),
        407 => {
            if aggregate::handle(a)? {
                return Ok(true);
            }
            leaf::handle(op, a)
        }
        408 => {
            if leaf::handle(op, a)? {
                return Ok(true);
            }
            hybrid::handle(a)
        }
        409 => bridge::handle(a),
        _ => Ok(false),
    }
}
