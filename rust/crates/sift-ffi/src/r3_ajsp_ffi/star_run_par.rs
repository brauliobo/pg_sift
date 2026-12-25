//! Live C-ABI cutover for `src/agg/star/run_par.c` (208 LOC) and `src/agg/star/first_row.c` (52 LOC).

use core::ffi::{c_char, c_int, c_void};

use super::join_lookup_found::{sift_agg_found_flat_bytes, sift_agg_found_flat_write};
use crate::agg2_planner_ffi::star_abi::{
    CSiftStarDim, maxalign, sift_star_dim_flat_bytes, sift_star_dim_flat_write,
};

/// The dimensions of a `SiftAggStarRun` for DSM flat serialization.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStarRunParView {
    pub ndims: c_int,
    pub dim: *mut CSiftStarDim,
    pub found: *mut *mut c_void,
}

#[inline]
unsafe fn run_view(r: *const c_void) -> CStarRunParView {
    let mut v = CStarRunParView {
        ndims: 0,
        dim: core::ptr::null_mut(),
        found: core::ptr::null_mut(),
    };
    // SAFETY: `r` is a valid `SiftAggStarRun*`.
    unsafe { super::s1_star_host::sift_star_host_run_view(r.cast(), (&raw mut v).cast()) };
    v
}

#[inline]
unsafe fn dim_flat_bytes(v: &CStarRunParView, d: usize) -> u64 {
    // SAFETY: `d < v.ndims`.
    unsafe {
        let f = *v.found.add(d);
        if !f.is_null() {
            return sift_agg_found_flat_bytes(f.cast());
        }
        let dim = v.dim.add(d);
        if !(*dim).lazy.is_null() {
            0
        } else {
            sift_star_dim_flat_bytes(dim)
        }
    }
}

/// Computes total DSM flat buffer size for all dimensions of `r` (`sift_agg_star_flat_bytes`).
///
/// # Safety
/// `r` must be a valid `SiftAggStarRun*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_flat_bytes(r: *const c_void) -> u64 {
    // SAFETY: `r` is valid.
    let v = unsafe { run_view(r) };
    let ndims = v.ndims as usize;
    let mut bytes = maxalign((2 * ndims * core::mem::size_of::<u64>()) as u64);
    for d in 0..ndims {
        // SAFETY: `d < ndims`.
        bytes += unsafe { dim_flat_bytes(&v, d) };
    }
    bytes
}

/// Serializes all dimensions of `r` into `dst`, returning total serialized dimension rows (`sift_agg_star_flat_write`).
///
/// # Safety
/// `r` must be valid and `dst` must have at least `sift_agg_star_flat_bytes(r)` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_flat_write(r: *const c_void, dst: *mut c_char) -> u64 {
    // SAFETY: `r` is valid.
    let v = unsafe { run_view(r) };
    let ndims = v.ndims as usize;
    let off = dst.cast::<u64>();
    let mut at = maxalign((2 * ndims * core::mem::size_of::<u64>()) as u64);
    let mut rows = 0u64;

    for d in 0..ndims {
        // SAFETY: `d < ndims` and `dst` has enough space.
        unsafe {
            *off.add(2 * d) = at;
            let f = *v.found.add(d);
            let dim = v.dim.add(d);
            if !f.is_null() {
                *off.add(2 * d + 1) = 1;
                sift_agg_found_flat_write(f.cast(), dst.add(at as usize));
            } else if !(*dim).lazy.is_null() {
                *off.add(2 * d + 1) = 2;
            } else {
                *off.add(2 * d + 1) = 0;
                sift_star_dim_flat_write(dim, dst.add(at as usize));
                rows += u64::from((*dim).nrows);
            }
            at += dim_flat_bytes(&v, d);
        }
    }
    rows
}
