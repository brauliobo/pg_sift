#![cfg(all(feature = "host-pg", feature = "testing"))]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::ptr;
use sift_abi::{HostMemCtx, HostMemTracker, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_agg::scan::fill::{CAggScan, sift_f2_agg_dict_leaves};

#[unsafe(no_mangle)]
unsafe extern "C" fn sift_host_alloc(
    _: *mut HostMemCtx,
    _: *mut HostMemTracker,
    _: usize,
    _: usize,
    _: bool,
    err: *mut SiftErrBuf,
) -> *mut u8 {
    unsafe { (*err).set(SiftStatus::ErrOom, "scan allocation failed", "", "") };
    ptr::null_mut()
}

#[test]
fn failed_scan_allocation_is_not_an_empty_leaf_list() {
    let scan = CAggScan::new_zeroed();
    let leaves = unsafe { sift_f2_agg_dict_leaves(&scan) };
    assert_eq!(leaves, Err(SiftError::oom("scan allocation failed", "")));
}
