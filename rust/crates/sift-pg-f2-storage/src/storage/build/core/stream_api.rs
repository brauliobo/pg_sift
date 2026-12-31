use crate::f2::storage::build::core::CStageSliceCursor;
use crate::f2::storage::build::core::commit::sift_r3_f2_build_drop;
use crate::f2::storage::build::core::stream_finish::sift_r3_part_stream_abort;
use crate::f2::storage::build::core::stream_write::sift_r3_part_stream_push_cursor_row;
use sift_abi::handles::*;
use sift_pg_base::pg::frame::global as pg_global;
pub unsafe extern "C" fn sift_f2_build_drop(bs: *mut sift_abi::HostF2Build, unwind: bool) {
    unsafe { pg_global::result(|| sift_r3_f2_build_drop(&*bs, unwind)) };
}
pub unsafe extern "C" fn sift_part_stream_push_cursor_row(w: *mut SiftPartStreamWriter, cur: *mut CStageSliceCursor) {
    unsafe {
        pg_global::result(|| sift_r3_part_stream_push_cursor_row(w.cast(), cur));
    }
}
pub unsafe extern "C" fn sift_part_stream_abort(w: *mut SiftPartStreamWriter) {
    unsafe { sift_r3_part_stream_abort(w.cast()) };
}
