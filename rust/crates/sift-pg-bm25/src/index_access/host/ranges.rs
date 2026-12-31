use crate::index_access::host::build::Bm25aRangesInfo;
use crate::index_access::requests::{self, Request};
use core::ffi::{c_int, c_void};
use sift_host::SiftError;
pub(crate) unsafe fn bm25a_ranges_info(shared: *const c_void, out: *mut Bm25aRangesInfo) {
    let a = requests::RangesInfo { shared: crate::host::ffi_input(shared), info: out.cast() };
    unsafe { a.invoke_infallible() };
}
pub(crate) unsafe fn bm25a_ranges_wait_try(shared: *mut c_void, kind: c_int, arg: c_int) -> Result<(), SiftError> {
    unsafe {
        requests::WaitRanges { kind: i64::from(kind), argument: i64::from(arg), shared: shared.cast() }.invoke()
    }?;
    Ok(())
}
pub(crate) unsafe fn bm25a_ranges_spin_op(shared: *mut c_void, op: c_int, arg: c_int) -> c_int {
    unsafe {
        requests::RangeLock {
            action: i64::from(op),
            argument: i64::from(arg),
            shared: shared.cast(),
            ..Default::default()
        }
        .invoke_infallible()
        .result as c_int
    }
}
pub(crate) unsafe fn bm25a_ranges_publish_leaf(shared: *mut c_void, ncuts: c_int, writers: c_int, stream: bool) {
    let a = requests::PublishRange {
        ready: stream,
        start: i64::from(ncuts),
        end: i64::from(writers),
        shared: shared.cast(),
    };
    unsafe { a.invoke_infallible() };
}
pub(crate) unsafe fn bm25a_ranges_segw_ext_fst(sw: *mut c_void) {
    unsafe { crate::writer::sift_segw_external_fst(sw.cast()) };
}
