use crate::f2::storage::common::{opt_raw_slice, raw_slice, raw_slice_mut};
use core::ffi::c_int;
use sift_f2_l0::proj_algo::{
    proj_leaves_unique, proj_mark_read_columns, proj_oid_fixed_orderable, window_rows,
};
/// C-ABI mirror of `SiftF2Bound` in `src/core/scan_types.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF2Bound {
    pub active: bool,
    pub desc: bool,
    pub nulls_first: bool,
    pub ties: bool,
    pub worst_null: bool,
    pub value: i64,
}
pub use crate::abi::sift_types::CTimeStride;
pub(crate) struct SiftRsProjWindowRowsArgs {
    pub(crate) iv: *const i64,
    pub(crate) nv: *const bool,
    pub(crate) tv: *const u8,
    pub(crate) len: c_int,
    pub(crate) key_lo: i64,
    pub(crate) key_hi: i64,
    pub(crate) r0_out: *mut c_int,
    pub(crate) r1_out: *mut c_int,
}
pub(crate) unsafe fn sift_rs_proj_window_rows(
    SiftRsProjWindowRowsArgs {
        iv,
        nv,
        tv,
        len,
        key_lo,
        key_hi,
        r0_out,
        r1_out,
    }: SiftRsProjWindowRowsArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = len.max(0) as usize;
        let (ivs, nvs, tvs) = (raw_slice(iv, n), raw_slice(nv, n), raw_slice(tv, n));
        let (r0, r1) = window_rows(ivs, nvs, tvs, key_lo, key_hi);
        {
            if let Some(p) = r0_out.as_mut() {
                *p = r0;
            }
            if let Some(p) = r1_out.as_mut() {
                *p = r1;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_proj_mark_read_columns(
    lay_leaves: *const i16,
    nlay: c_int,
    parent: *const i16,
    ncols: c_int,
    want: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let (nl, nc) = (nlay.max(0) as usize, ncols.max(0) as usize);
    unsafe {
        proj_mark_read_columns(
            raw_slice(lay_leaves, nl),
            opt_raw_slice(parent, nc),
            raw_slice_mut(want, nc),
        );
    }
    Ok(())
}
pub(crate) unsafe fn sift_rs_proj_leaves_unique(
    key_leaves: *const i16,
    nkeys: c_int,
    inc_leaves: *const i16,
    ninc: c_int,
    unique_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (ks, is) = (
            raw_slice(key_leaves, nkeys.max(0) as usize),
            raw_slice(inc_leaves, ninc.max(0) as usize),
        );
        let ok = proj_leaves_unique(ks, is);
        if let Some(p) = unique_out.as_mut() {
            *p = ok;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_proj_oid_orderable(
    typid: u32,
    res_out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    let v = match proj_oid_fixed_orderable(typid) {
        Some(true) => 1,
        Some(false) => 0,
        None => -1,
    };
    unsafe {
        if let Some(p) = res_out.as_mut() {
            *p = v;
        }
    }
    Ok(())
}
