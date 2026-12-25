//! Thin C-ABI shims for safe `sift_f2_l0::proj_algo` and `sift_f2_l0::scan_algo`
//! backing `src/col/f2/proj/{scan,am}.c` and `src/col/f2/scan/{scan,sparse_part}.c`.

use core::ffi::c_int;

use crate::ffi_guard;
use crate::r3_f2_gp_ffi::{opt_raw_slice, raw_slice, raw_slice_mut};
use sift_abi::{SiftErrBuf, SiftStatus};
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

/// C-ABI mirror of `SiftTimeStride` in `src/col/f2/f2.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTimeStride {
    pub time_min: i64,
    pub time_max: i64,
}

/// # Safety
/// Pointer arguments must satisfy C-ABI validity and alignment for their lengths.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_proj_window_rows(
    iv: *const i64,
    nv: *const bool,
    tv: *const u8,
    len: c_int,
    key_lo: i64,
    key_hi: i64,
    r0_out: *mut c_int,
    r1_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let n = len.max(0) as usize;
        // SAFETY: caller provides `n`-element slices for `iv`, `nv`, `tv`.
        let (ivs, nvs, tvs) = unsafe { (raw_slice(iv, n), raw_slice(nv, n), raw_slice(tv, n)) };
        let (r0, r1) = window_rows(ivs, nvs, tvs, key_lo, key_hi);
        // SAFETY: `r0_out` and `r1_out` are checked for null before writing.
        unsafe {
            if let Some(p) = r0_out.as_mut() {
                *p = r0;
            }
            if let Some(p) = r1_out.as_mut() {
                *p = r1;
            }
        }
        Ok(())
    })
}

/// # Safety
/// `lay_leaves`, `parent`, and `want` must be valid for their declared lengths (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_proj_mark_read_columns(
    lay_leaves: *const i16,
    nlay: c_int,
    parent: *const i16,
    ncols: c_int,
    want: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (nl, nc) = (nlay.max(0) as usize, ncols.max(0) as usize);
        // SAFETY: caller provides valid arrays of `nl` and `nc` elements.
        unsafe {
            proj_mark_read_columns(
                raw_slice(lay_leaves, nl),
                opt_raw_slice(parent, nc),
                raw_slice_mut(want, nc),
            );
        }
        Ok(())
    })
}

/// # Safety
/// `key_leaves` and `inc_leaves` must be valid for `nkeys` and `ninc` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_proj_leaves_unique(
    key_leaves: *const i16,
    nkeys: c_int,
    inc_leaves: *const i16,
    ninc: c_int,
    unique_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides `nkeys` and `ninc` elements.
        let (ks, is) = unsafe {
            (
                raw_slice(key_leaves, nkeys.max(0) as usize),
                raw_slice(inc_leaves, ninc.max(0) as usize),
            )
        };
        let ok = proj_leaves_unique(ks, is);
        // SAFETY: null-checked before writing.
        unsafe {
            if let Some(p) = unique_out.as_mut() {
                *p = ok;
            }
        }
        Ok(())
    })
}

/// # Safety
/// `res_out` may be null or a valid writable pointer (`1` = true, `0` = false, `-1` = check collation).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_proj_oid_orderable(
    typid: u32,
    res_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let v = match proj_oid_fixed_orderable(typid) {
            Some(true) => 1,
            Some(false) => 0,
            None => -1,
        };
        // SAFETY: null-checked before writing.
        unsafe {
            if let Some(p) = res_out.as_mut() {
                *p = v;
            }
        }
        Ok(())
    })
}
