use crate::plan::abi::star::{maxalign, sift_star_dim_flat_bytes, sift_star_dim_flat_write};
use crate::plan::join::lookup_found::{sift_agg_found_flat_bytes, sift_agg_found_flat_write};
use crate::plan::star::run::CSiftAggStarRun;
use core::ffi::c_char;
#[inline]
fn dim_flat_bytes(r: &CSiftAggStarRun, d: usize) -> u64 {
    if let Some(found) = r.found(d) {
        return sift_agg_found_flat_bytes(found);
    }
    let dim = &r.dim[d];
    if !dim.lazy.is_null() { 0 } else { sift_star_dim_flat_bytes(dim) }
}
pub fn sift_agg_star_flat_bytes(r: &CSiftAggStarRun) -> u64 {
    let ndims = r.ext().ndims as usize;
    let mut bytes = maxalign((2 * ndims * core::mem::size_of::<u64>()) as u64);
    for d in 0..ndims {
        bytes += dim_flat_bytes(r, d);
    }
    bytes
}
pub unsafe fn sift_agg_star_flat_write(r: &CSiftAggStarRun, dst: &mut [core::mem::MaybeUninit<u8>]) -> u64 {
    unsafe {
        let base = dst.as_mut_ptr().cast::<c_char>();
        let ndims = r.ext().ndims as usize;
        let off = base.cast::<u64>();
        let mut at = maxalign((2 * ndims * core::mem::size_of::<u64>()) as u64);
        let mut rows = 0u64;
        for d in 0..ndims {
            *off.add(2 * d) = at;
            let f = r.found(d);
            let dim = &r.dim[d];
            if let Some(found) = f {
                *off.add(2 * d + 1) = 1;
                let len = sift_agg_found_flat_bytes(found) as usize;
                let slice = &mut dst[at as usize..][..len];
                sift_agg_found_flat_write(found, slice);
            } else if !dim.lazy.is_null() {
                *off.add(2 * d + 1) = 2;
            } else {
                *off.add(2 * d + 1) = 0;
                sift_star_dim_flat_write(
                    dim,
                    crate::guard::opt_slice_mut(base.add(at as usize).cast(), sift_star_dim_flat_bytes(dim) as usize),
                );
                rows += u64::from(dim.nrows);
            }
            at += dim_flat_bytes(r, d);
        }
        rows
    }
}
