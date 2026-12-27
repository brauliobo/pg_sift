use crate::f2::storage::build::core::commit::{
    sift_r3_f2_build_abort_ranged, sift_r3_f2_build_commit_ranged, sift_r3_f2_build_drop,
    sift_r3_f2_build_fuse_decide, sift_r3_f2_build_rel, sift_r3_f2_build_stage_merge,
    sift_r3_f2_build_stage_p1_summary, sift_r3_f2_build_stage_plan_claims,
    sift_r3_f2_build_stage_set_shared_codecs, sift_r3_f2_build_use_range_out,
};
use crate::f2::storage::build::core::stream_finish::sift_r3_part_stream_abort;
use crate::f2::storage::build::core::stream_write::sift_r3_part_stream_push_cursor_row;
use crate::f2::storage::build::core::{CBuildRangeOut, CStageSliceCursor};
use crate::f2::storage::common::{pg_rs_call, pg_rs_call_out};
use core::ffi::{c_int, c_void};
use core::ptr;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_use_range_out(
    bs: *mut sift_abi::HostF2Build,
    out: *mut CBuildRangeOut,
) {
    unsafe { sift_r3_f2_build_use_range_out(bs, out) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_stage_p1_summary(
    bs: *const sift_abi::HostF2Build,
) -> *mut c_void {
    unsafe { sift_r3_f2_build_stage_p1_summary(bs) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_stage_set_shared_codecs(
    bs: *mut sift_abi::HostF2Build,
    sc: *mut c_void,
) {
    unsafe { sift_r3_f2_build_stage_set_shared_codecs(bs, sc) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_stage_plan_claims(
    bs: *const sift_abi::HostF2Build,
    claims: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_f2_build_stage_plan_claims(bs, claims, eb)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_stage_merge(
    bs: *mut sift_abi::HostF2Build,
    claims: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_f2_build_stage_merge(bs, claims, eb)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_rel(bs: *const sift_abi::HostF2Build) -> *const c_void {
    unsafe { sift_r3_f2_build_rel(bs) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_fuse_decide(
    bs: *mut sift_abi::HostF2Build,
    sc: *const c_void,
    nparticipants: c_int,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_r3_f2_build_fuse_decide(bs, sc, nparticipants, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_f2_build_drop(bs: *mut sift_abi::HostF2Build, unwind: bool) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_r3_f2_build_drop(bs, unwind, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_abort_ranged(bs: *mut sift_abi::HostF2Build) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_r3_f2_build_abort_ranged(bs, eb)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_build_commit_ranged(bs: *mut sift_abi::HostF2Build) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |any, eb| {
            sift_r3_f2_build_commit_ranged(bs, any, eb)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_stream_push_cursor_row(
    w: *mut c_void,
    cur: *mut CStageSliceCursor,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_part_stream_push_cursor_row(w, cur, eb)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_stream_abort(w: *mut c_void) {
    unsafe { sift_r3_part_stream_abort(w) };
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_build_core_stream_api: sift_pg_base::FnTable<2> =
    sift_pg_base::FnTable([
        sift_f2_build_drop as *const ::core::ffi::c_void,
        sift_part_stream_abort as *const ::core::ffi::c_void,
    ]);
