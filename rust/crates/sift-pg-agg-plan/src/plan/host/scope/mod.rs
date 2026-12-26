//! Rust-side dispatcher for slimmed `agg_plan_pg_bridge.c` ops (`300..=306`).

pub use crate::plan::host::exec::{p2u, u2p};
#[cfg(feature = "host-pg")]
pub mod compose;
#[cfg(feature = "host-pg")]
pub mod scope_ops;
#[cfg(feature = "host-pg")]
pub mod shape;

use sift_host::SiftError;

use crate::plan::host::client::SiftApArgs;

pub fn handle(op: u32, a: &mut SiftApArgs) -> Result<bool, SiftError> {
    if scope_ops::handle(op, a)? {
        return Ok(true);
    }
    match op {
        300..=303 => shape::handle(op, a),
        304..=306 => compose::handle(op, a),
        _ => Ok(false),
    }
}
