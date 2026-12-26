//! C-ABI data shared by aggregate execution and `sift-ffi` (plan unnest cursor).

use sift_abi::ffi::CSiftArrayLayout;

/// C-ABI mirror of `SiftUnnestIn` (`src/agg/unnest/unnest.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUnnestIn {
    pub lay: *const CSiftArrayLayout,
    pub parent_mask: *const u64,
    pub elem_mask: *const u64,
    pub poison: *const u64,
    pub doc_valid: *const u64,
    pub left: bool,
}
