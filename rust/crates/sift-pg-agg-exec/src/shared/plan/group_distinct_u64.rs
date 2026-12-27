//! C-ABI data shared by aggregate execution and `sift-ffi` (plan group distinct u64).

use sift_planner::distinct_u64::DistinctU64Core;

/// Opaque FFI handle wrapping `DistinctU64Core`.
#[derive(Debug)]
pub struct SiftRsDistinctU64(pub DistinctU64Core);
