use crate::plan::abi::star::{maxalign, sift_star_dim_flat_bytes, sift_star_dim_flat_write};
use crate::plan::join::lookup_found::{sift_agg_found_flat_bytes, sift_agg_found_flat_write};
use crate::plan::star::run::CSiftAggStarRun;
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
pub fn sift_agg_star_flat_write(r: &CSiftAggStarRun, dst: &mut [core::mem::MaybeUninit<u8>]) -> u64 {
    let ndims = r.ext().ndims as usize;
    let mut at = maxalign((2 * ndims * core::mem::size_of::<u64>()) as u64);
    let mut rows = 0u64;
    for d in 0..ndims {
        let f = r.found(d);
        let dim = &r.dim[d];
        let tag = if f.is_some() {
            1u64
        } else if !dim.lazy.is_null() {
            2u64
        } else {
            0u64
        };
        let hdr_off = d * 16;
        for (slot, byte) in dst[hdr_off..hdr_off + 8].iter_mut().zip(at.to_ne_bytes()) {
            slot.write(byte);
        }
        for (slot, byte) in dst[hdr_off + 8..hdr_off + 16].iter_mut().zip(tag.to_ne_bytes()) {
            slot.write(byte);
        }
        if let Some(found) = f {
            let len = sift_agg_found_flat_bytes(found) as usize;
            sift_agg_found_flat_write(found, &mut dst[at as usize..][..len]);
        } else if dim.lazy.is_null() {
            let len = sift_star_dim_flat_bytes(dim) as usize;
            unsafe { sift_star_dim_flat_write(dim, &mut dst[at as usize..][..len]) };
            rows += u64::from(dim.nrows);
        }
        at += dim_flat_bytes(r, d);
    }
    rows
}
