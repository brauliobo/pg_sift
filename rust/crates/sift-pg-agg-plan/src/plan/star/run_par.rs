use crate::plan::abi::star::{maxalign, sift_star_dim_flat_bytes, sift_star_dim_flat_write};
use crate::plan::join::lookup_found::{sift_agg_found_flat_bytes, sift_agg_found_flat_write};
use core::ffi::{c_char, c_int, c_void};
use sift_pg_agg_abi::plan_star::CSiftStarDim;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStarRunParView {
    pub ndims: c_int,
    pub dim: *mut CSiftStarDim,
    pub found: *mut *mut c_void,
}
#[inline]
unsafe fn run_view(r: *const sift_abi::PgNode) -> CStarRunParView {
    let mut v = CStarRunParView {
        ndims: 0,
        dim: core::ptr::null_mut(),
        found: core::ptr::null_mut(),
    };
    unsafe { crate::plan::star::host::sift_star_host_run_view(r.cast(), (&raw mut v).cast()) };
    v
}
#[inline]
fn dim_flat_bytes(v: &CStarRunParView, d: usize) -> u64 {
    unsafe {
        let f = *v.found.add(d);
        if !f.is_null() {
            return sift_agg_found_flat_bytes(f.cast());
        }
        let dim = v.dim.add(d);
        if !(*dim).lazy.is_null() {
            0
        } else {
            sift_star_dim_flat_bytes(&*dim)
        }
    }
}
pub unsafe fn sift_agg_star_flat_bytes(r: *const sift_abi::handles::SiftAggStarRun) -> u64 {
    let v = unsafe { run_view(r.cast()) };
    let ndims = v.ndims as usize;
    let mut bytes = maxalign((2 * ndims * core::mem::size_of::<u64>()) as u64);
    for d in 0..ndims {
        bytes += dim_flat_bytes(&v, d);
    }
    bytes
}
pub unsafe fn sift_agg_star_flat_write(
    r: *const sift_abi::handles::SiftAggStarRun,
    dst: *mut c_char,
) -> u64 {
    unsafe {
        let v = run_view(r.cast());
        let ndims = v.ndims as usize;
        let off = dst.cast::<u64>();
        let mut at = maxalign((2 * ndims * core::mem::size_of::<u64>()) as u64);
        let mut rows = 0u64;
        for d in 0..ndims {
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
                sift_star_dim_flat_write(&*dim, dst.add(at as usize));
                rows += u64::from((*dim).nrows);
            }
            at += dim_flat_bytes(&v, d);
        }
        rows
    }
}
