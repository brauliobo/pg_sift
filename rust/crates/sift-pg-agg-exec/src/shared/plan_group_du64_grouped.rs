//! C-ABI data shared by aggregate execution and `sift-ffi` (plan group du64 grouped).

use sift_planner::distinct_du64g::Du64GCore;

/// Opaque FFI handle wrapping `Du64GCore`.
#[derive(Debug)]
pub struct SiftRsDu64G(pub Du64GCore);
