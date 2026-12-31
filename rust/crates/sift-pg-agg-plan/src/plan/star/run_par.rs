use crate::plan::abi::star::{maxalign, sift_star_dim_flat_bytes, sift_star_dim_flat_write};
use crate::plan::join::lookup_found::{sift_agg_found_flat_bytes, sift_agg_found_flat_write};
use crate::plan::star::run::CSiftAggStarRun;
use core::ffi::c_char;
#[inline]
fn dim_flat_bytes(r: &CSiftAggStarRun, d: usize) -> u64 {
    let f = r.found(d);
    if !f.is_null() {
        return sift_agg_found_flat_bytes(unsafe { &*f.cast() });
    }
    let dim = &r.dim[d];
    if !dim.lazy.is_null() { 0 } else { sift_star_dim_flat_bytes(dim) }
}
pub unsafe fn sift_agg_star_flat_bytes(r: *const sift_abi::handles::SiftAggStarRun) -> u64 {
    let r = unsafe { &*r.cast::<CSiftAggStarRun>() };
    let ndims = r.ext().ndims as usize;
    let mut bytes = maxalign((2 * ndims * core::mem::size_of::<u64>()) as u64);
    for d in 0..ndims {
        bytes += dim_flat_bytes(r, d);
    }
    bytes
}
pub unsafe fn sift_agg_star_flat_write(r: *const sift_abi::handles::SiftAggStarRun, dst: *mut c_char) -> u64 {
    unsafe {
        let r = &*r.cast::<CSiftAggStarRun>();
        let ndims = r.ext().ndims as usize;
        let off = dst.cast::<u64>();
        let mut at = maxalign((2 * ndims * core::mem::size_of::<u64>()) as u64);
        let mut rows = 0u64;
        for d in 0..ndims {
            *off.add(2 * d) = at;
            let f = r.found(d);
            let dim = &r.dim[d];
            if !f.is_null() {
                *off.add(2 * d + 1) = 1;
                let found = &*f.cast();
                let len = sift_agg_found_flat_bytes(found) as usize;
                let slice = crate::guard::opt_slice_mut(dst.add(at as usize).cast::<u8>(), len);
                sift_agg_found_flat_write(found, slice);
            } else if !dim.lazy.is_null() {
                *off.add(2 * d + 1) = 2;
            } else {
                *off.add(2 * d + 1) = 0;
                sift_star_dim_flat_write(dim, dst.add(at as usize));
                rows += u64::from(dim.nrows);
            }
            at += dim_flat_bytes(r, d);
        }
        rows
    }
}
