//! The operations on one cell of a wide or float accumulator that only C has.
use sift_abi::acc::Acc;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CSiftAggCall;
use sift_pg_agg_abi::vector::CSiftVec;
use sift_pg_base::guard::{call_host, host_out};
use sift_pg_base::host_result;

unsafe extern "C" {
    fn sift_ap_cell_flags(
        call: *const CSiftAggCall,
        vec: *const CSiftVec,
        row: u16,
        out: &mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    safe fn sift_ap_cell_set_nan(acc: &mut Acc, err: &mut SiftErrBuf) -> SiftStatus;
    fn sift_ap_cell_fsum_add(
        call: *const CSiftAggCall,
        acc: *mut Acc,
        vec: *const CSiftVec,
        row: u16,
        cols: *mut i64,
        top: &mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    safe fn sift_ap_cell_fsum_set(acc: &mut Acc, cols: &[i64; 3], err: &mut SiftErrBuf) -> SiftStatus;
    fn sift_ap_cell_add_row(acc: *mut Acc, vec: *const CSiftVec, row: u16, err: *mut SiftErrBuf) -> SiftStatus;
    safe fn sift_ap_cell_combine(acc: &mut Acc, from: &Acc, err: &mut SiftErrBuf) -> SiftStatus;
    safe fn sift_ap_cell_set_i128(acc: &mut Acc, lo: u64, hi: i64, err: &mut SiftErrBuf) -> SiftStatus;
    fn sift_ap_cell_narrow_int(vec: *const CSiftVec, row: u16, out: &mut i64, err: *mut SiftErrBuf) -> SiftStatus;
}

/// Whether the aggregate takes NaN (1), sums wide (2), and whether the row is NaN (4) and valid (8).
pub(super) fn flags(call: &CSiftAggCall, vec: Option<&CSiftVec>, row: u16) -> Result<u64, SiftError> {
    let vec = vec.map_or(core::ptr::null(), core::ptr::from_ref);
    // SAFETY: `vec` is null or holds `row`.
    host_out(0, |out, err| unsafe { sift_ap_cell_flags(call, vec, row, out, err) })
}

pub(super) fn set_nan(acc: &mut Acc) -> Result<(), SiftError> {
    call_host(|err| sift_ap_cell_set_nan(acc, err))
}

/// Adds the float of `row`, and gives the top column that it wrote to `cols`, or a negative number.
pub(super) fn fsum_add(
    call: &CSiftAggCall,
    acc: &mut Acc,
    vec: &CSiftVec,
    row: u16,
    cols: &mut [i64; 3],
) -> Result<i64, SiftError> {
    // SAFETY: `vec` holds `row`, and the float sum of a cell has three columns.
    host_out(0, |top, err| unsafe { sift_ap_cell_fsum_add(call, acc, vec, row, cols.as_mut_ptr(), top, err) })
}

pub(super) fn fsum_set(acc: &mut Acc, cols: &[i64; 3]) -> Result<(), SiftError> {
    call_host(|err| sift_ap_cell_fsum_set(acc, cols, err))
}

pub(super) fn add_row(acc: &mut Acc, vec: &CSiftVec, row: u16) -> Result<(), SiftError> {
    // SAFETY: `vec` holds `row`.
    unsafe { host_result!(sift_ap_cell_add_row(acc, vec, row)) }
}

pub(super) fn combine(acc: &mut Acc, from: &Acc) -> Result<(), SiftError> {
    call_host(|err| sift_ap_cell_combine(acc, from, err))
}

pub(super) fn set_i128(acc: &mut Acc, lo: u64, hi: i64) -> Result<(), SiftError> {
    call_host(|err| sift_ap_cell_set_i128(acc, lo, hi, err))
}

pub(super) fn narrow_int(vec: &CSiftVec, row: u16) -> Result<i64, SiftError> {
    // SAFETY: `vec` holds `row`.
    host_out(0, |out, err| unsafe { sift_ap_cell_narrow_int(vec, row, out, err) })
}
