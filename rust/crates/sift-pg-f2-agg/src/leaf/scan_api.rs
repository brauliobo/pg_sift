use core::ffi::{c_int, c_void};

use sift_abi::col::SIFT_COL_CMP_SHAPE;
use sift_abi::{HostRel, SiftErrBuf};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftColPred};

pub use crate::leaf::index_access::*;
pub use crate::leaf::pg_context::*;
pub(crate) use crate::leaf::pg_req::sift_f2as_pg_phase;
pub use crate::preagg::ord::*;
pub use crate::proj::host::*;
pub use crate::proj::qual_store::*;

/// Pure-Rust mirror of `sift_f2_pred_nleaves` (`col/f2/pred/ffi.h`).
#[inline]
pub unsafe fn sift_f2_pred_nleaves(defs: *const SiftColDef, p: *const SiftColPred) -> c_int {
    unsafe {
        if (*p).op == SIFT_COL_CMP_SHAPE {
            c_int::from((*defs.add((*p).col as usize)).lanes)
        } else {
            1
        }
    }
}

#[inline]
pub unsafe fn sift_f2e_pg_part_read_sec(
    rel: *mut HostRel,
    part: *const c_void,
    zs: *const c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe { crate::abi_readers::sift_f2e_pg_part_read_sec(rel, part, zs, off, len, dst, err) }
}
