//! Extended PG-API leaf re-exports for `r3_f2as_ffi` (ordered scan, AM, plan, qual, store).

use core::ffi::{c_int, c_void};

use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred};
use sift_abi::SiftErrBuf;
use sift_abi::col::SIFT_COLOP_SHAPE;

pub use crate::f2::agg::compat::f2_source::host_proj::*;
pub use crate::f2::agg::compat::f2_source::pg_bridge_a::*;
pub use crate::f2::agg::compat::f2_source::pg_bridge_b::*;
pub(crate) use crate::f2::agg::compat::f2_source::pg_req::sift_f2as_pg_phase;
pub use crate::f2::agg::compat::f2_source::preagg_ord::*;
pub use crate::f2::agg::compat::f2_source::qual_store::*;

/// Pure-Rust mirror of `sift_f2_pred_nleaves` (`col/f2/pred/pred.h`).
#[inline]
pub(crate) unsafe fn sift_f2_pred_nleaves(defs: *const SiftColDef, p: *const SiftColPred) -> c_int {
    unsafe {
        if (*p).op == SIFT_COLOP_SHAPE {
            c_int::from((*defs.add((*p).col as usize)).lanes)
        } else {
            1
        }
    }
}

#[inline]
pub unsafe fn sift_f2e_pg_part_read_sec(
    rel: *mut c_void,
    part: *const c_void,
    zs: *const c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        crate::f2::agg::abi_readers::sift_f2e_pg_part_read_sec(rel, part, zs, off, len, dst, err)
    }
}
