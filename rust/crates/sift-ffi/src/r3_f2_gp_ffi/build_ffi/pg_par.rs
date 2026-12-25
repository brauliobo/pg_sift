//! Pure-Rust parallel build, stage, and concurrent validation PG leaf wrappers
//! replacing `src/host_pg/f2_build_pg{,_stage,_validate}.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use std::ffi::CString;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_check_interrupts;
use crate::f2d_storage_ffi::granule_abi::CStringInfoData;
use crate::f2d_storage_ffi::stor_pg::{SiftF2StorReq, st_op_res};
use crate::r3_f2_gp_ffi::bl_pg::{SiftF2BlReq, bl_fast, bl_op, bl_op_res, bl_phase_visit};
use crate::r3_f2_gp_ffi::build_ffi::par::{CParLeader, CParMember, CParWorker};
use crate::r3_f2_gp_ffi::build_ffi::stage_abi::CF2Stage;
use crate::r3_f2_gp_ffi::build_ffi::validate::{
    CBuildSnapshot, CCandidateRows, CValidateIndexState, CValidationPlan,
};
use crate::r3_f2_gp_ffi::build_ffi::{CBuildRange, CBuildRangeOut};
use crate::r3_f2_gp_ffi::du_pg::unit_to_status;

const VALIDATE_BLOCKS_PER_WORD: u32 = 64;
const VALIDATE_QUEUE_BYTES: c_int = 16 * 1024;
const VALIDATE_STORE_KB: c_int = 256;
const SIFT_VALIDATION_VM_FLAG: u32 = 1 << 0; // VISIBILITYMAP_ALL_VISIBLE

/* ---- `build_ffi/par/mod.rs` hooks ---- */

pub unsafe fn sift_r3_par_workers_info_try(
    heap: *mut c_void,
    info: *mut c_void,
    req_out: *mut c_int,
    blocks_out: *mut u32,
    tuples_out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::r3_f2_gp_ffi::bl_pg::bl_req(0, 0, heap, info);
    let st = unsafe { bl_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe {
            (*req_out, *blocks_out, *tuples_out) = (r.i32s[2], r.u32s[0], r.f64s[0]);
        }
    }
    st
}

pub unsafe fn sift_r3_par_worker_number() -> c_int {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 5;
    unsafe { bl_fast(1, &mut r) };
    r.i32s[2]
}

pub unsafe fn sift_r3_par_pcxt_nworkers(pcxt: *const c_void) -> c_int {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 6;
    r.p[0] = pcxt.cast_mut();
    unsafe { bl_fast(1, &mut r) };
    r.i32s[2]
}

pub unsafe fn sift_r3_par_pcxt_seg(pcxt: *const c_void) -> *mut c_void {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 6;
    r.p[0] = pcxt.cast_mut();
    unsafe { bl_fast(1, &mut r) };
    r.p[1]
}

pub unsafe fn sift_r3_par_spin_init(lock: *mut u8) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 0;
    r.p[0] = lock.cast();
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_spin_acquire(lock: *mut u8) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 1;
    r.p[0] = lock.cast();
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_spin_release(lock: *mut u8) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 2;
    r.p[0] = lock.cast();
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_add_worker_batches(sh_slot: *mut c_int) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 7;
    r.p[0] = sh_slot.cast();
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_merge_worker_batches(sh_val: c_int) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 8;
    r.i32s[2] = sh_val;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_set_col_workers(n: c_int) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 9;
    r.i32s[2] = n;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_tuplesort_est(np: c_int) -> usize {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 10;
    r.i32s[2] = np;
    unsafe { bl_fast(1, &mut r) };
    r.u64s[0] as usize
}

pub unsafe fn sift_r3_par_scan_est_try(
    heap: *mut c_void,
    snap: *mut c_void,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 1;
    r.p[0] = heap;
    r.p[1] = snap;
    let st = unsafe { bl_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.u64s[0] as usize };
    }
    st
}

pub unsafe fn sift_r3_par_dsa_min_size() -> usize {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 11;
    unsafe { bl_fast(1, &mut r) };
    r.u64s[0] as usize
}

pub unsafe fn sift_r3_par_bulk_file_private(index: *mut c_void) -> bool {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 12;
    r.p[0] = index;
    unsafe { bl_fast(1, &mut r) };
    r.i32s[2] != 0
}

pub unsafe fn sift_r3_par_common_init(
    common: *mut u8,
    heap: *mut c_void,
    index: *mut c_void,
    concurrent: bool,
) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 13;
    r.i32s[2] = i32::from(concurrent);
    r.p[0] = common.cast();
    r.p[1] = heap;
    r.p[2] = index;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_barrier_init(bar: *mut u8) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 14;
    r.p[0] = bar.cast();
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_barrier_await_try(
    member: *mut CParMember,
    np: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 0;
    r.i32s[2] = np;
    r.p[0] = member.cast();
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_barrier_lead_try(
    member: *mut CParMember,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 1;
    r.p[0] = member.cast();
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_barrier_arrive_try(
    member: *mut CParMember,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::bl_pg::bl_op_bool(
            2,
            1,
            2,
            0,
            member.cast(),
            ptr::null_mut(),
            2,
            ok_out,
            err,
        )
    }
}

pub unsafe fn sift_r3_par_stage_dsa_tranche_try(
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::r3_f2_gp_ffi::bl_pg::bl_op_i32(2, 1, 3, ptr::null_mut(), 2, out, err) }
}

pub unsafe fn sift_r3_par_commit_tranche_try(out: *mut c_int, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::r3_f2_gp_ffi::bl_pg::bl_op_i32(2, 1, 4, ptr::null_mut(), 2, out, err) }
}

pub unsafe fn sift_r3_par_tranche_register(id: c_int, is_dsa: bool) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 15;
    r.i32s[2] = id;
    r.i32s[3] = i32::from(is_dsa);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_fileset_init_try(
    fs: *mut u8,
    seg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 0;
    r.p[0] = fs.cast();
    r.p[1] = seg;
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_fileset_attach_try(
    fs: *mut u8,
    seg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 1;
    r.p[0] = fs.cast();
    r.p[1] = seg;
    unsafe { bl_op(2, &mut r, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_par_dsa_create_in_place_try(
    place: *mut c_void,
    sz: usize,
    tranche: c_int,
    seg: *mut c_void,
    init_seg: usize,
    max_seg: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 2;
    r.i32s[2] = tranche;
    r.p[0] = place;
    r.p[1] = seg;
    r.u64s[0] = sz as u64;
    r.u64s[1] = init_seg as u64;
    r.u64s[2] = max_seg as u64;
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_dsa_attach_in_place_try(
    place: *mut c_void,
    seg: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 3;
    r.p[0] = place;
    r.p[1] = seg;
    let st = unsafe { bl_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[2] };
    }
    st
}

pub unsafe fn sift_r3_par_dsa_detach(dsa: *mut c_void) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 16;
    r.p[0] = dsa;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_init_scan_try(
    heap: *mut c_void,
    pscan: *mut c_void,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 2;
    r.p[0] = heap;
    r.p[1] = pscan;
    r.p[2] = snap;
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_tuplesort_init_try(
    ss: *mut c_void,
    np: c_int,
    seg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 4;
    r.i32s[2] = np;
    r.p[0] = ss;
    r.p[1] = seg;
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_tuplesort_attach_try(
    ss: *mut c_void,
    seg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 5;
    r.p[0] = ss;
    r.p[1] = seg;
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_beginscan_parallel_try(
    heap: *mut c_void,
    pscan: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = 3;
    r.p[0] = heap;
    r.p[1] = pscan;
    let st = unsafe { bl_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[2] };
    }
    st
}

pub unsafe fn sift_r3_par_enter_try(
    concurrent: bool,
    out: *mut *mut CParLeader,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 3;
    r.i32s[1] = 0;
    r.i32s[2] = i32::from(concurrent);
    let st = unsafe { bl_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[0].cast() };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_par_setup_try(
    ldr: *mut CParLeader,
    nworkers: c_int,
    shared_sz: usize,
    parts_sz: usize,
    snap: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::r3_f2_gp_ffi::bl_pg::bl_req(3, 1, ldr.cast(), snap);
    r.i32s[2] = nworkers;
    r.u64s[0] = shared_sz as u64;
    r.u64s[1] = parts_sz as u64;
    let st = unsafe { bl_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = r.i32s[3] != 0 };
    }
    st
}

pub unsafe fn sift_r3_par_launch_try(
    ldr: *mut CParLeader,
    index: *mut c_void,
    nworkers: c_int,
    phase: *mut CParMember,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = crate::r3_f2_gp_ffi::bl_pg::bl_req(3, 2, ldr.cast(), index);
    r.i32s[2] = nworkers;
    r.p[2] = phase.cast();
    let st = unsafe { bl_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = r.i32s[3] != 0 };
    }
    st
}

pub unsafe fn sift_r3_par_wait_try(ldr: *mut CParLeader, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 3;
    r.i32s[1] = 3;
    r.p[0] = ldr.cast();
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_fuse_share_try(
    fz: *mut c_void,
    at: *mut c_void,
    fs: *mut u8,
    pcxt: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 0;
    r.p[0] = fz;
    r.p[1] = at;
    r.p[2] = fs.cast();
    r.p[3] = pcxt;
    unsafe { bl_op(2, &mut r, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_par_fuse_par_leader_try(
    fz: *mut c_void,
    fs: *mut u8,
    dsa: *mut c_void,
    splits: *const CBuildRange,
    rout: *const CBuildRangeOut,
    nranges: c_int,
    concurrent: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 1;
    r.i32s[2] = nranges;
    r.i32s[3] = i32::from(concurrent);
    r.p[0] = fz;
    r.p[1] = fs.cast();
    r.p[2] = dsa;
    r.p[3] = splits.cast_mut().cast();
    r.p[4] = rout.cast_mut().cast();
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_fuse_par_worker_try(
    at: *mut c_void,
    fs: *mut u8,
    dsa: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 2;
    r.p[0] = at;
    r.p[1] = fs.cast();
    r.p[2] = dsa;
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_fuse_par_cleanup_try(
    at: *mut c_void,
    dsa: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 3;
    r.p[0] = at;
    r.p[1] = dsa;
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_worker_begin_try(
    w: *mut CParWorker,
    toc: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 3;
    r.i32s[1] = 4;
    r.p[0] = w.cast();
    r.p[1] = toc;
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_worker_enter_globals(
    index: *mut c_void,
    file_private: bool,
    outer_b: *mut u32,
    outer_bulk: *mut u32,
) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 17;
    r.i32s[2] = i32::from(file_private);
    r.p[0] = index;
    unsafe { bl_fast(1, &mut r) };
    unsafe {
        *outer_b = r.u32s[0];
        *outer_bulk = r.u32s[1];
    }
}

pub unsafe fn sift_r3_par_worker_leave_globals(outer_b: u32, outer_bulk: u32) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 18;
    r.u32s[0] = outer_b;
    r.u32s[1] = outer_bulk;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_worker_register_abort(bs: *mut c_void) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 19;
    r.p[0] = bs;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_worker_clear_abort() {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = 20;
    unsafe { bl_fast(1, &mut r) };
}

/* ---- `build_ffi/stage_abi.rs` hooks ---- */

pub unsafe fn sift_r3_st_max_safe_fds() -> c_int {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 5;
    unsafe { bl_fast(1, &mut r) };
    r.i32s[2]
}

pub unsafe fn sift_r3_st_dsa_alloc0_try(
    dsa: *mut c_void,
    bytes: usize,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 6;
    r.i32s[1] = 1;
    r.p[0] = dsa;
    r.u64s[0] = bytes as u64;
    let st = unsafe { bl_op(1, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.u64s[0] };
    }
    st
}

pub unsafe fn sift_r3_st_dsa_alloc_no_oom_try(
    dsa: *mut c_void,
    bytes: usize,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 6;
    r.i32s[1] = 2;
    r.p[0] = dsa;
    r.u64s[0] = bytes as u64;
    let st = unsafe { bl_op(1, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.u64s[0] };
    }
    st
}

pub unsafe fn sift_r3_st_buffile_create_fileset_try(
    fs: *mut c_void,
    name: *const c_char,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 5;
    r.i32s[1] = 0;
    r.p[0] = fs;
    r.p[1] = name.cast_mut().cast();
    let st = unsafe { bl_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[2] };
    }
    st
}

pub unsafe fn sift_r3_st_buffile_open_fileset_try(
    fs: *mut c_void,
    name: *const c_char,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 5;
    r.i32s[1] = 1;
    r.p[0] = fs;
    r.p[1] = name.cast_mut().cast();
    let st = unsafe { bl_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.p[2] };
    }
    st
}

pub unsafe fn sift_r3_st_buffile_delete_fileset_try(
    fs: *mut c_void,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 5;
    r.i32s[1] = 2;
    r.p[0] = fs;
    r.p[1] = name.cast_mut().cast();
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_st_buffile_export_close_try(
    bf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 5;
    r.i32s[1] = 3;
    r.p[0] = bf;
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_st_buffile_close_try(bf: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 5;
    r.i32s[1] = 4;
    r.p[0] = bf;
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_st_buffile_close_slot(slot: *mut *mut c_void, unwind: bool) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 6;
    r.i32s[2] = i32::from(unwind);
    r.p[0] = slot.cast();
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_st_buffile_read_try(
    bf: *mut c_void,
    dst: *mut c_void,
    len: usize,
    got_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 5;
    r.i32s[1] = 5;
    r.p[0] = bf;
    r.p[1] = dst;
    r.u64s[0] = len as u64;
    let st = unsafe { bl_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *got_out = r.u64s[1] as usize };
    }
    st
}

pub unsafe fn sift_r3_st_sb_enlarge_try(
    si: *mut CStringInfoData,
    need: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 5;
    r.i32s[1] = 6;
    r.i32s[2] = need;
    r.p[0] = si.cast();
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_st_stats_set_cur(stats: *mut c_void) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 7;
    r.p[0] = stats;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_st_stats_add_pool(st: *const CF2Stage, delta: i64) {
    #[cfg(feature = "testing")]
    {
        let stats = unsafe { (*st).stats };
        if stats.is_null() {
            return;
        }
        let cur_a = unsafe { &*stats.cast::<AtomicU64>() };
        let peak_a = unsafe { &*stats.cast::<u8>().add(8).cast::<AtomicU64>() };
        let cur = if delta >= 0 {
            cur_a
                .fetch_add(delta as u64, Ordering::Relaxed)
                .wrapping_add(delta as u64)
        } else {
            let d = delta.unsigned_abs();
            cur_a.fetch_sub(d, Ordering::Relaxed).wrapping_sub(d)
        };
        let mut peak = peak_a.load(Ordering::Relaxed);
        while cur > peak {
            match peak_a.compare_exchange_weak(peak, cur, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => break,
                Err(v) => peak = v,
            }
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = (st, delta);
}

pub unsafe fn sift_r3_st_stats_add_spill(
    st: *const CF2Stage,
    bytes: u64,
    files: u64,
    slices: u64,
    check_val: bool,
) {
    #[cfg(feature = "testing")]
    {
        let stats = unsafe { (*st).stats };
        if !stats.is_null() {
            let base = stats.cast::<u8>();
            if bytes > 0 {
                unsafe { &*base.add(16).cast::<AtomicU64>() }.fetch_add(bytes, Ordering::Relaxed);
            }
            if files > 0 {
                unsafe { &*base.add(24).cast::<AtomicU64>() }.fetch_add(files, Ordering::Relaxed);
            }
            if slices > 0 {
                unsafe { &*base.add(32).cast::<AtomicU64>() }.fetch_add(slices, Ordering::Relaxed);
            }
        }
        if check_val && unsafe { sift_r3_st_in_validation() } {
            unsafe { sift_r3_st_stats_add(6, bytes) };
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = (st, bytes, files, slices, check_val);
}

pub unsafe fn sift_r3_st_stats_add(field_id: c_int, count: u64) {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 10;
    r.i32s[2] = field_id;
    r.u64s[0] = count;
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_st_stats_first_claim(st: *const CF2Stage, part: u64) {
    #[cfg(feature = "testing")]
    {
        let stats = unsafe { (*st).stats };
        if !stats.is_null() {
            unsafe { &*stats.cast::<u8>().add(112).cast::<AtomicU64>() }
                .store(part, Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = (st, part);
}

pub unsafe fn sift_r3_st_in_validation() -> bool {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 2;
    r.i32s[1] = 12;
    unsafe { bl_fast(1, &mut r) };
    r.i32s[2] != 0
}

pub unsafe fn sift_r3_st_gate_build_write_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default();
    r.i32s[0] = 4;
    r.i32s[1] = 1;
    unsafe { bl_op(1, &mut r, err) }
}

pub unsafe fn sift_r3_st_phase_visit(which: c_int) {
    unsafe { bl_phase_visit(0, which) };
}
