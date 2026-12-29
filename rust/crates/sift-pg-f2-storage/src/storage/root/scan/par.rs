use crate::f2::storage::common::pg_rs_call_out;
use crate::f2::storage::source_root::sift_f2rs_par_part_flags;
use crate::guard::run_ffi;
use crate::storage::root::scan::prims::{
    sift_f2s3_par_morsel_begin_try, sift_f2s3_par_morsel_run_try, sift_f2s3_par_morsel_set_cdview,
    sift_f2s3_par_morsel_set_tids_unneeded, sift_f2s3_par_morsel_set_view,
    sift_f2s3_par_plan_build_try, sift_f2s3_par_plan_stream_try, sift_f2s3_par_stream_fixed,
    sift_f2s3_par_stream_parts_try, sift_f2s3_par_stream_ref_try, sift_f2s3_par_visit_window,
};
use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::handles::{SiftParPartRef, SiftParPlan, SiftPendDelIndex, SiftPlanStream};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::wire::SIFT_PARTDIR_MAX_LEVEL;
use sift_f2_wire::page::BLCKSZ;
use sift_pg_base::pg::frame::global as pg_global;
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_plan_window() -> usize {
    unsafe {
        sift_f2s3_par_visit_window();
        let fixed = sift_f2s3_par_stream_fixed();
        sift_f2_agg::f2_root::par_pin_state::plan_window_bytes(
            SIFT_PARTDIR_MAX_LEVEL as usize,
            BLCKSZ,
            fixed,
        )
    }
}
pub unsafe extern "C" fn sift_f2_stream_ref(stream: *mut SiftPlanStream, r: *const SiftParPartRef) {
    unsafe {
        sift_pg_base::pg::frame::global::result(|| {
            sift_f2s3_par_stream_ref_try(stream.cast(), r.cast())
        })
    };
}

pub unsafe fn sift_f2_stream_parts_matching(
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    match_fn: *const c_void,
    visit: *const c_void,
    state: *mut c_void,
) -> usize {
    let min_bytes = sift_f2_plan_window();
    unsafe {
        pg_rs_call_out(rel, 0usize, |out, eb| {
            run_ffi(eb, || {
                sift_f2s3_par_stream_parts_try(
                    rel, snap, bytes, min_bytes, emit, arg, match_fn, visit, state, out,
                )
            })
        })
    }
}
pub unsafe extern "C" fn sift_f2_stream_parts(
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    visit: *const c_void,
    state: *mut c_void,
) -> usize {
    unsafe { sift_f2_stream_parts_matching(rel, snap, bytes, emit, arg, ptr::null(), visit, state) }
}
pub unsafe extern "C" fn sift_f2_par_plan_build(
    scan: *mut sift_abi::HostIndexScan,
    out: *mut SiftParPlan,
) {
    let _ = (INVALID_BLOCK_NUMBER, sift_f2rs_par_part_flags, zeroed::<u8>);
    unsafe { pg_global::result(|| sift_f2s3_par_plan_build_try(scan, out.cast())) };
}
pub unsafe extern "C" fn sift_f2_par_plan_stream(
    scan: *mut sift_abi::HostIndexScan,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
) -> usize {
    unsafe {
        pg_global::result_out(0usize, |out| {
            sift_f2s3_par_plan_stream_try(scan, bytes, emit, arg, out)
        })
    }
}
pub unsafe extern "C" fn sift_f2_scan_morsel_begin(
    scan: *mut sift_abi::HostIndexScan,
    sink: *const c_void,
    arg: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
    staged: *const SiftPendDelIndex,
) {
    unsafe {
        pg_global::result(|| {
            sift_f2s3_par_morsel_begin_try(scan, sink, arg, leaves, nleaves, staged.cast())
        });
    }
}
pub unsafe fn sift_f2_scan_morsel_set_view(scan: *mut sift_abi::HostIndexScan, view: *const u64) {
    unsafe { sift_f2s3_par_morsel_set_view(scan.cast(), view) };
}
pub unsafe fn sift_f2_scan_morsel_set_cdview(
    scan: *mut sift_abi::HostIndexScan,
    read_fn: *const c_void,
    arg: *mut c_void,
) {
    unsafe { sift_f2s3_par_morsel_set_cdview(scan.cast(), read_fn, arg) };
}
pub unsafe fn sift_f2_scan_morsel_set_tids_unneeded(
    scan: *mut sift_abi::HostIndexScan,
    tids_unneeded: bool,
) {
    unsafe { sift_f2s3_par_morsel_set_tids_unneeded(scan, tids_unneeded) };
}
pub unsafe extern "C" fn sift_f2_scan_morsel(
    scan: *mut sift_abi::HostIndexScan,
    r: *const SiftParPartRef,
    first: u32,
    n: u32,
) {
    unsafe {
        pg_global::result(|| sift_f2s3_par_morsel_run_try(scan, r.cast(), first, n));
    }
}
