//! C-ABI data shared by aggregate execution and `sift-ffi` (plan group distinct tiered).

use sift_planner::distinct_tiered::TieredSetCore;

/// Opaque FFI handle wrapping `TieredSetCore`.
#[derive(Debug)]
pub struct SiftRsTieredSet(pub TieredSetCore);
