#[cfg(feature = "host-pg")]
#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::ptr;
use sift_abi::{HostMemCtx, HostMemTracker, SiftErrBuf, SiftStatus};
use sift_pg_core::sys::root::extent::{SiftExtVec, SiftExtent};

#[unsafe(no_mangle)]
extern "C" fn sift_host_realloc(_: *mut u8, _: *mut HostMemTracker, _: usize, err: &mut SiftErrBuf) -> *mut u8 {
    err.set(SiftStatus::ErrLimit, "extent growth refused", "", "reduce the batch");
    ptr::null_mut()
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_alloc(
    _: *mut HostMemCtx,
    _: *mut HostMemTracker,
    _: usize,
    _: usize,
    _: bool,
    err: &mut SiftErrBuf,
) -> *mut u8 {
    err.set(SiftStatus::ErrCanceled, "", "", "");
    ptr::null_mut()
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_free(_: *mut u8) {
    unreachable!()
}

#[test]
fn release_list_preserves_realloc_error_and_extent() {
    let mut extent = SiftExtent { start: 1, nblocks: 2 };
    let mut list = SiftExtVec { ext: &mut extent, n: 1, cap: 1 };
    // SAFETY: the test host rejects growth without touching the single live slot.
    let result = unsafe { list.release_list() }.append(&[SiftExtent { start: 7, nblocks: 1 }]);
    assert_eq!((list.ext, list.n, list.cap), (&raw mut extent, 1, 1));
    assert_eq!(result, Err(sift_host::SiftError::limit("extent growth refused", "reduce the batch")));
}

#[test]
fn reserve_preserves_cancellation() {
    use sift_pg_core::sys::root::filter::{FilterBuilder, SiftFilter};
    let mut filter = SiftFilter {
        sb: ptr::null_mut(),
        row: ptr::null_mut(),
        mcxt: ptr::null_mut(),
        nsb: 0,
        nrow: 0,
        capsb: 0,
        caprow: 0,
        tuples: 0,
        exact_pages: 0,
        lossy_pages: 0,
    };
    // SAFETY: both array slots are empty and the test host refuses the first allocation.
    let result = unsafe { FilterBuilder::borrow(&mut filter) }.add_tbm_page(1, false, &[1], 1024);
    assert_eq!(result, Err(sift_host::SiftError::canceled()));
    assert_eq!((filter.nsb, filter.capsb), (0, 0));
}

#[test]
fn failed_drain_leaves_both_lists_intact() {
    let mut src_extent = SiftExtent { start: 7, nblocks: 1 };
    let mut dst_extent = SiftExtent { start: 1, nblocks: 2 };
    let mut src = SiftExtVec { ext: &mut src_extent, n: 1, cap: 1 };
    let mut dst = SiftExtVec { ext: &mut dst_extent, n: 1, cap: 1 };
    // SAFETY: the two lists own separate live slots and the test host rejects growth.
    let result = unsafe { dst.release_list().drain(src.release_list()) };
    assert_eq!(result, Err(sift_host::SiftError::limit("extent growth refused", "reduce the batch")));
    assert_eq!((dst.ext, dst.n, dst.cap), (&raw mut dst_extent, 1, 1));
    assert_eq!((src.ext, src.n, src.cap), (&raw mut src_extent, 1, 1));
}
