//! Extended PG-API leaf re-exports for `r3_f2as_ffi` (ordered scan, AM, plan, qual, store).

use core::ffi::{c_int, c_void};

use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred};
use sift_abi::SiftErrBuf;
use sift_abi::col::SIFT_COLOP_SHAPE;

pub use super::migrated_host_proj::*;
pub use super::migrated_preagg_ord::*;
pub use super::migrated_qual_store::*;
pub use super::pg_bridge_a::*;
pub use super::pg_bridge_b::*;
pub(crate) use super::pg_req::sift_f2as_pg_phase;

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

unsafe extern "C" {
    pub fn sift_f2e_pg_part_read_sec(
        rel: *mut c_void,
        part: *const c_void,
        zs: *const c_void,
        off: u64,
        len: u64,
        dst: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> bool;
}
