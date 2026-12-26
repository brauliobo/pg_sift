//! C-ABI FFI cutover for `src/col/f2/agg/preagg_elem_where.c` (`col/f2/agg/preagg_elem.h`):
//! - `sift_agg_preagg_elem_where_passes`

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::sift_f2e_pg_elem_eval_one;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_vec::VEC_WORDS;

use crate::agg_exec_f2_ffi::{CSiftStrView, CSiftVec};
use crate::f2e_f2agg_ffi::preagg_elem::sift_agg_preagg_dict_str_vec;
use crate::f2e_f2agg_ffi::preagg_scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use sift_abi::SiftErrBuf;

use crate::f2::agg::consts::SIFT_AGG_XELEM_COLS;

/// Evaluates element WHERE predicates on a single preagg cell (`sift_agg_preagg_elem_where_passes`).
///
/// # Safety
/// `grp`, `cdim`, `dict`, `ev`, and `eev` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_elem_where_passes(
    grp: *const CSiftPreaggGroupHdr,
    cdim: *const c_int,
    dict: *const CSiftKeyDict,
    ev: *const CSiftVec,
    eev: *mut c_void,
    eev_cols: u64,
) -> bool {
    if grp.is_null() || cdim.is_null() || ev.is_null() || eev.is_null() {
        return false;
    }
    // SAFETY: `grp` is valid.
    let gr = unsafe { &*grp };
    let mut ev1 = [crate::f2::agg::compat::f2e_f2agg_ffi::make_sift_vec(
        ptr::null_mut(),
        ptr::null_mut(),
        0,
        false,
        false,
        0,
        ptr::null(),
    ); SIFT_AGG_XELEM_COLS];
    let mut buf1 = [CSiftStrView::empty(); SIFT_AGG_XELEM_COLS];
    let mut valid1 = [0u64; SIFT_AGG_XELEM_COLS];
    let mut keep = [0u64; VEC_WORDS];

    let mut m = eev_cols;
    while m != 0 {
        let c = m.trailing_zeros() as usize;
        m &= m - 1;
        if c >= SIFT_AGG_XELEM_COLS {
            return false;
        }
        // SAFETY: `c` indexes `cdim` and `ev`.
        let d = unsafe { *cdim.add(c) };
        if d < 0 {
            return false;
        }
        // SAFETY: `c` indexes `ev`.
        let ev_ty = unsafe { (*ev.add(c)).r#type };
        ev1[c] = crate::f2::agg::compat::f2e_f2agg_ffi::make_sift_vec(
            ptr::addr_of_mut!(buf1[c]).cast::<c_void>(),
            ptr::addr_of_mut!(valid1[c]),
            1,
            false,
            true,
            ev_ty,
            ptr::null(),
        );
        let du = d as usize;
        if ((gr.dim_null_mask >> du) & 1) == 0 {
            // SAFETY: `ev1[c]` and `dict[du]` are valid.
            unsafe {
                sift_agg_preagg_dict_str_vec(&mut ev1[c], dict.add(du), gr.keys[du], 0);
            }
            valid1[c] = 1;
        }
    }
    // SAFETY: PG_TRY-guarded C hook calls `sift_agg_elem_eval(eev, ev1, 0, 1, NULL, keep)`.
    unsafe {
        sift_f2e_pg_elem_eval_one(
            eev,
            ev1.as_ptr(),
            keep.as_mut_ptr(),
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    };
    (keep[0] & 1) != 0
}
