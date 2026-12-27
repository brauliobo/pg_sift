//! Format 2 parallel scan streaming, planning, and morsel execution
//! (replaces `src/host_pg/f2_root_pg_par.c`).

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_manifest::wire::SIFT_PARTDIR_MAX_LEVEL;
use sift_f2_wire::page::BLCKSZ;

use crate::f2::storage::common::{check_eb, pg_rs_call_out};
use crate::f2::storage::source_root::{sift_f2rs_par_part_flags, sift_f2rs_plan_window_bytes};
use crate::guard::run_ffi;

use crate::storage::root::scan::prims::sift_f2s3_par_morsel_begin_try;
use crate::storage::root::scan::prims::sift_f2s3_par_morsel_run_try;
use crate::storage::root::scan::prims::sift_f2s3_par_morsel_set_cdview;
use crate::storage::root::scan::prims::sift_f2s3_par_morsel_set_view;
use crate::storage::root::scan::prims::sift_f2s3_par_plan_build_try;
use crate::storage::root::scan::prims::sift_f2s3_par_plan_stream_try;
use crate::storage::root::scan::prims::sift_f2s3_par_stream_fixed;
use crate::storage::root::scan::prims::sift_f2s3_par_stream_parts_try;
use crate::storage::root::scan::prims::sift_f2s3_par_stream_ref_try;
use crate::storage::root::scan::prims::sift_f2s3_par_visit_window;

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_plan_window() -> usize {
    // SAFETY: reads fixed struct size and bumps visit counter.
    unsafe {
        sift_f2s3_par_visit_window();
        let fixed = sift_f2s3_par_stream_fixed();
        sift_f2rs_plan_window_bytes(SIFT_PARTDIR_MAX_LEVEL as usize, BLCKSZ, fixed)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stream_ref(stream: *mut c_void, r: *const c_void) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_f2s3_par_stream_ref_try(stream, r)
        })
    };
}

#[allow(clippy::too_many_arguments)]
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
                let mut ceb = SiftErrBuf::zeroed();
                let st = sift_f2s3_par_stream_parts_try(
                    rel, snap, bytes, min_bytes, emit, arg, match_fn, visit, state, out, &mut ceb,
                );
                check_eb(st, &ceb)
            })
        })
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_par_plan_build(scan: *mut c_void, out: *mut c_void) {
    let _ = (INVALID_BLOCK_NUMBER, sift_f2rs_par_part_flags, zeroed::<u8>);
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_f2s3_par_plan_build_try(scan, out)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_par_plan_stream(
    scan: *mut c_void,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
) -> usize {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(ptr::null_mut(), 0usize, |out| {
            sift_f2s3_par_plan_stream_try(scan, bytes, emit, arg, out)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_morsel_begin(
    scan: *mut c_void,
    sink: *const c_void,
    arg: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
    staged: *const c_void,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_f2s3_par_morsel_begin_try(scan, sink, arg, leaves, nleaves, staged)
        });
    }
}

pub unsafe fn sift_f2_scan_morsel_set_view(scan: *mut c_void, view: *const u64) {
    unsafe { sift_f2s3_par_morsel_set_view(scan, view) };
}

pub unsafe fn sift_f2_scan_morsel_set_cdview(
    scan: *mut c_void,
    read_fn: *const c_void,
    arg: *mut c_void,
) {
    unsafe { sift_f2s3_par_morsel_set_cdview(scan, read_fn, arg) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_morsel(
    scan: *mut c_void,
    r: *const c_void,
    first: u32,
    n: u32,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_f2s3_par_morsel_run_try(scan, r, first, n)
        });
    }
}
