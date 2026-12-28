use crate::f2::storage::build::core::CStageSliceCursor;
use crate::f2::storage::build::core::commit::{sift_r3_f2_build_drop, sift_r3_f2_build_rel};
use crate::f2::storage::build::core::stream_finish::sift_r3_part_stream_abort;
use crate::f2::storage::build::core::stream_write::sift_r3_part_stream_push_cursor_row;
use core::ffi::c_void;
use sift_abi::handles::*;
use sift_pg_base::pg::frame::global as pg_global;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_rel(bs: *const sift_abi::HostF2Build) -> *const c_void {
    unsafe { sift_r3_f2_build_rel(bs) }
}
pub unsafe extern "C" fn sift_f2_build_drop(bs: *mut sift_abi::HostF2Build, unwind: bool) {
    unsafe { pg_global::call(|eb| sift_r3_f2_build_drop(bs, unwind, eb)) };
}
pub unsafe extern "C" fn sift_part_stream_push_cursor_row(
    w: *mut SiftPartStreamWriter,
    cur: *mut CStageSliceCursor,
) {
    unsafe {
        pg_global::call(|eb| sift_r3_part_stream_push_cursor_row(w.cast(), cur, eb));
    }
}
pub unsafe extern "C" fn sift_part_stream_abort(w: *mut SiftPartStreamWriter) {
    unsafe { sift_r3_part_stream_abort(w.cast()) };
}
