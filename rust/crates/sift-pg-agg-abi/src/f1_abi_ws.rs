//! C-ABI data shared by the aggregate planner and `sift-ffi` (f1 abi ws).

use core::ffi::c_int;
use core::ffi::c_void;

pub use sift_pg_base::abi::consts::SIFT_VEC_PAD;

pub use sift_pg_base::abi::consts::SIFT_VEC_ALIGN;

pub use sift_pg_agg_exec::shared::plan_expr_lower::SIFT_AGG_MAX_MASKS;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftParPlanC {
    pub refs: *mut c_void,
    pub ref_bytes: usize,
    pub nrefs: c_int,
    pub staged_dead: *mut u64,
    pub nstaged: u32,
    pub pad_36: [u8; 20],
}
