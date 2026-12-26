//! Rust-side dispatcher for slimmed `agg_plan_pg_d.c` ops (`300..=306`).

pub(crate) use crate::agg::plan::host::exec::{p2u, u2p};
#[cfg(feature = "host-pg")]
pub(crate) mod compose;
#[cfg(feature = "host-pg")]
pub(crate) mod ext;
#[cfg(feature = "host-pg")]
pub(crate) mod shape;

use sift_host::SiftError;

use crate::agg::plan::host::client::SiftApArgs;

pub(crate) fn handle(op: u32, a: &mut SiftApArgs) -> Result<bool, SiftError> {
    if ext::handle(op, a)? {
        return Ok(true);
    }
    match op {
        300..=303 => shape::handle(op, a),
        304..=306 => compose::handle(op, a),
        _ => Ok(false),
    }
}
