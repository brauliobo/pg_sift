//! Pure-Rust parallel build, stage, and concurrent validation PG leaf wrappers
//! replacing `src/host_pg/f2_build_pg{,_stage,_validate}.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::granule::CStringInfoData;
use crate::f2::storage::build::bl_pg::{SiftF2BlReq, bl_fast, bl_op, bl_phase_visit};
use crate::f2::storage::build::core::par::{CParLeader, CParMember, CParWorker};
use crate::f2::storage::build::core::stage_abi::CF2Stage;
use crate::f2::storage::build::core::{CBuildRange, CBuildRangeOut};

/* ---- `build_ffi/par/mod.rs` hooks ---- */

pub unsafe fn sift_r3_par_workers_info_try(
    heap: *mut c_void,
    info: *mut c_void,
    req_out: *mut c_int,
    blocks_out: *mut u32,
    tuples_out: *mut f64,
) -> Result<(), sift_host::SiftError> {
    let mut r = crate::f2::storage::build::bl_pg::bl_req(0, 0, heap, info);
    unsafe { crate::storage::build::bl_pg::bl_op_res(2, &mut r) }?;

    unsafe {
        (*req_out, *blocks_out, *tuples_out) = (r.i32s[2], r.u32s[0], r.f64s[0]);
    }

    Ok(())
}

pub unsafe fn sift_r3_par_worker_number() -> c_int {
    let mut r = SiftF2BlReq::default().with_i32s([1, 5]);
    unsafe { bl_fast(1, &mut r) };
    r.i32s[2]
}

pub unsafe fn sift_r3_par_pcxt_nworkers(pcxt: *const c_void) -> c_int {
    let mut r = SiftF2BlReq::default()
        .with_i32s([1, 6])
        .with_ptrs([pcxt.cast_mut()]);
    unsafe { bl_fast(1, &mut r) };
    r.i32s[2]
}

pub unsafe fn sift_r3_par_pcxt_seg(pcxt: *const c_void) -> *mut c_void {
    let mut r = SiftF2BlReq::default()
        .with_i32s([1, 6])
        .with_ptrs([pcxt.cast_mut()]);
    unsafe { bl_fast(1, &mut r) };
    r.p[1]
}

pub unsafe fn sift_r3_par_spin_init(lock: *mut u8) {
    let mut r = SiftF2BlReq::default()
        .with_i32s([2, 0])
        .with_ptrs([lock.cast()]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_spin_acquire(lock: *mut u8) {
    let mut r = SiftF2BlReq::default()
        .with_i32s([2, 1])
        .with_ptrs([lock.cast()]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_spin_release(lock: *mut u8) {
    let mut r = SiftF2BlReq::default()
        .with_i32s([2, 2])
        .with_ptrs([lock.cast()]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_add_worker_batches(sh_slot: *mut c_int) {
    let mut r = SiftF2BlReq::default()
        .with_i32s([1, 7])
        .with_ptrs([sh_slot.cast()]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_merge_worker_batches(sh_val: c_int) {
    let mut r = SiftF2BlReq::default().with_i32s([1, 8, sh_val]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_set_col_workers(n: c_int) {
    let mut r = SiftF2BlReq::default().with_i32s([1, 9, n]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_tuplesort_est(np: c_int) -> usize {
    let mut r = SiftF2BlReq::default().with_i32s([1, 10, np]);
    unsafe { bl_fast(1, &mut r) };
    r.u64s[0] as usize
}

pub unsafe fn sift_r3_par_scan_est_try(
    heap: *mut c_void,
    snap: *mut c_void,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([0, 1])
        .with_ptrs([heap, snap]);
    let st = unsafe { bl_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.u64s[0] as usize };
    }
    st
}

pub unsafe fn sift_r3_par_dsa_min_size() -> usize {
    let mut r = SiftF2BlReq::default().with_i32s([1, 11]);
    unsafe { bl_fast(1, &mut r) };
    r.u64s[0] as usize
}

pub unsafe fn sift_r3_par_bulk_file_private(index: *mut c_void) -> bool {
    let mut r = SiftF2BlReq::default().with_i32s([1, 12]).with_ptrs([index]);
    unsafe { bl_fast(1, &mut r) };
    r.i32s[2] != 0
}

pub unsafe fn sift_r3_par_common_init(
    common: *mut u8,
    heap: *mut c_void,
    index: *mut c_void,
    concurrent: bool,
) {
    let mut r = SiftF2BlReq::default()
        .with_i32s([1, 13, i32::from(concurrent)])
        .with_ptrs([common.cast(), heap, index]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_barrier_init(bar: *mut u8) {
    let mut r = SiftF2BlReq::default()
        .with_i32s([1, 14])
        .with_ptrs([bar.cast()]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_barrier_await_try(
    member: *mut CParMember,
    np: c_int,
) -> Result<(), sift_host::SiftError> {
    let mut r = SiftF2BlReq::default()
        .with_i32s([1, 0, np])
        .with_ptrs([member.cast()]);
    unsafe { crate::storage::build::bl_pg::bl_op_res(2, &mut r) }
}

pub unsafe fn sift_r3_par_barrier_lead_try(
    member: *mut CParMember,
) -> Result<(), sift_host::SiftError> {
    let mut r = SiftF2BlReq::default()
        .with_i32s([1, 1])
        .with_ptrs([member.cast()]);
    unsafe { crate::storage::build::bl_pg::bl_op_res(2, &mut r) }
}

pub unsafe fn sift_r3_par_barrier_arrive_try(
    member: *mut CParMember,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::build::bl_pg::bl_op_bool(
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
    unsafe { crate::f2::storage::build::bl_pg::bl_op_i32(2, 1, 3, ptr::null_mut(), 2, out, err) }
}

pub unsafe fn sift_r3_par_commit_tranche_try(out: *mut c_int, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::f2::storage::build::bl_pg::bl_op_i32(2, 1, 4, ptr::null_mut(), 2, out, err) }
}

pub unsafe fn sift_r3_par_tranche_register(id: c_int, is_dsa: bool) {
    let mut r = SiftF2BlReq::default().with_i32s([1, 15, id, i32::from(is_dsa)]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_fileset_init_try(
    fs: *mut u8,
    seg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([2, 0])
        .with_ptrs([fs.cast(), seg]);
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_fileset_attach_try(
    fs: *mut u8,
    seg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut r = SiftF2BlReq::default()
        .with_i32s([2, 1])
        .with_ptrs([fs.cast(), seg]);
    unsafe { crate::storage::build::bl_pg::bl_op_res(2, &mut r) }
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
    let mut r = SiftF2BlReq::default()
        .with_i32s([2, 2, tranche])
        .with_ptrs([place, seg])
        .with_u64s([sz as u64, init_seg as u64, max_seg as u64]);
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_dsa_attach_in_place_try(
    place: *mut c_void,
    seg: *mut c_void,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut r = SiftF2BlReq::default()
        .with_i32s([2, 3])
        .with_ptrs([place, seg]);
    unsafe { crate::storage::build::bl_pg::bl_op_res(2, &mut r) }?;

    unsafe { *out = r.p[2] };

    Ok(())
}

pub unsafe fn sift_r3_par_dsa_detach(dsa: *mut c_void) {
    let mut r = SiftF2BlReq::default().with_i32s([1, 16]).with_ptrs([dsa]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_init_scan_try(
    heap: *mut c_void,
    pscan: *mut c_void,
    snap: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([0, 2])
        .with_ptrs([heap, pscan, snap]);
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_tuplesort_init_try(
    ss: *mut c_void,
    np: c_int,
    seg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([2, 4, np])
        .with_ptrs([ss, seg]);
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_tuplesort_attach_try(
    ss: *mut c_void,
    seg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut r = SiftF2BlReq::default()
        .with_i32s([2, 5])
        .with_ptrs([ss, seg]);
    unsafe { crate::storage::build::bl_pg::bl_op_res(2, &mut r) }
}

pub unsafe fn sift_r3_par_beginscan_parallel_try(
    heap: *mut c_void,
    pscan: *mut c_void,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut r = SiftF2BlReq::default()
        .with_i32s([0, 3])
        .with_ptrs([heap, pscan]);
    unsafe { crate::storage::build::bl_pg::bl_op_res(2, &mut r) }?;

    unsafe { *out = r.p[2] };

    Ok(())
}

pub unsafe fn sift_r3_par_enter_try(
    concurrent: bool,
    out: *mut *mut CParLeader,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default().with_i32s([3, 0, i32::from(concurrent)]);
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
) -> Result<(), sift_host::SiftError> {
    let mut r = crate::f2::storage::build::bl_pg::bl_req(3, 1, ldr.cast(), snap);
    r.i32s[2] = nworkers;
    r.u64s[0] = shared_sz as u64;
    r.u64s[1] = parts_sz as u64;
    unsafe { crate::storage::build::bl_pg::bl_op_res(2, &mut r) }?;

    unsafe { *ok_out = r.i32s[3] != 0 };

    Ok(())
}

pub unsafe fn sift_r3_par_launch_try(
    ldr: *mut CParLeader,
    index: *mut c_void,
    nworkers: c_int,
    phase: *mut CParMember,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut r = crate::f2::storage::build::bl_pg::bl_req(3, 2, ldr.cast(), index);
    r.i32s[2] = nworkers;
    r.p[2] = phase.cast();
    unsafe { crate::storage::build::bl_pg::bl_op_res(2, &mut r) }?;

    unsafe { *ok_out = r.i32s[3] != 0 };

    Ok(())
}

pub unsafe fn sift_r3_par_wait_try(ldr: *mut CParLeader, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([3, 3])
        .with_ptrs([ldr.cast()]);
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_fuse_share_try(
    fz: *mut c_void,
    at: *mut c_void,
    fs: *mut u8,
    pcxt: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([4, 0])
        .with_ptrs([fz, at, fs.cast(), pcxt]);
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
) -> Result<(), sift_host::SiftError> {
    let mut r = SiftF2BlReq::default()
        .with_i32s([4, 1, nranges, i32::from(concurrent)])
        .with_ptrs([
            fz,
            fs.cast(),
            dsa,
            splits.cast_mut().cast(),
            rout.cast_mut().cast(),
        ]);
    unsafe { crate::storage::build::bl_pg::bl_op_res(2, &mut r) }
}

pub unsafe fn sift_r3_par_fuse_par_worker_try(
    at: *mut c_void,
    fs: *mut u8,
    dsa: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut r = SiftF2BlReq::default()
        .with_i32s([4, 2])
        .with_ptrs([at, fs.cast(), dsa]);
    unsafe { crate::storage::build::bl_pg::bl_op_res(2, &mut r) }
}

pub unsafe fn sift_r3_par_fuse_par_cleanup_try(
    at: *mut c_void,
    dsa: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut r = SiftF2BlReq::default()
        .with_i32s([4, 3])
        .with_ptrs([at, dsa]);
    unsafe { crate::storage::build::bl_pg::bl_op_res(2, &mut r) }
}

pub unsafe fn sift_r3_par_worker_begin_try(
    w: *mut CParWorker,
    toc: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([3, 4])
        .with_ptrs([w.cast(), toc]);
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_par_worker_enter_globals(
    index: *mut c_void,
    file_private: bool,
    outer_b: *mut u32,
    outer_bulk: *mut u32,
) {
    let mut r = SiftF2BlReq::default()
        .with_i32s([1, 17, i32::from(file_private)])
        .with_ptrs([index]);
    unsafe { bl_fast(1, &mut r) };
    unsafe {
        *outer_b = r.u32s[0];
        *outer_bulk = r.u32s[1];
    }
}

pub unsafe fn sift_r3_par_worker_leave_globals(outer_b: u32, outer_bulk: u32) {
    let mut r = SiftF2BlReq::default()
        .with_i32s([1, 18])
        .with_u32s([outer_b, outer_bulk]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_worker_register_abort(bs: *mut c_void) {
    let mut r = SiftF2BlReq::default().with_i32s([1, 19]).with_ptrs([bs]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_par_worker_clear_abort() {
    let mut r = SiftF2BlReq::default().with_i32s([1, 20]);
    unsafe { bl_fast(1, &mut r) };
}

/* ---- `build_ffi/stage_abi.rs` hooks ---- */

pub unsafe fn sift_r3_st_max_safe_fds() -> c_int {
    let mut r = SiftF2BlReq::default().with_i32s([2, 5]);
    unsafe { bl_fast(1, &mut r) };
    r.i32s[2]
}

pub unsafe fn sift_r3_st_dsa_alloc0_try(
    dsa: *mut c_void,
    bytes: usize,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([6, 1])
        .with_ptrs([dsa])
        .with_u64s([bytes as u64]);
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
) -> Result<(), sift_host::SiftError> {
    let mut r = SiftF2BlReq::default()
        .with_i32s([6, 2])
        .with_ptrs([dsa])
        .with_u64s([bytes as u64]);
    unsafe { crate::storage::build::bl_pg::bl_op_res(1, &mut r) }?;

    unsafe { *out = r.u64s[0] };

    Ok(())
}

pub unsafe fn sift_r3_st_buffile_create_fileset_try(
    fs: *mut c_void,
    name: *const c_char,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default()
        .with_i32s([5, 0])
        .with_ptrs([fs, name.cast_mut().cast()]);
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
) -> Result<(), sift_host::SiftError> {
    let mut r = SiftF2BlReq::default()
        .with_i32s([5, 1])
        .with_ptrs([fs, name.cast_mut().cast()]);
    unsafe { crate::storage::build::bl_pg::bl_op_res(2, &mut r) }?;

    unsafe { *out = r.p[2] };

    Ok(())
}

pub unsafe fn sift_r3_st_buffile_delete_fileset_try(
    fs: *mut c_void,
    name: *const c_char,
) -> Result<(), sift_host::SiftError> {
    let mut r = SiftF2BlReq::default()
        .with_i32s([5, 2])
        .with_ptrs([fs, name.cast_mut().cast()]);
    unsafe { crate::storage::build::bl_pg::bl_op_res(2, &mut r) }
}

pub unsafe fn sift_r3_st_buffile_export_close_try(
    bf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2BlReq::default().with_i32s([5, 3]).with_ptrs([bf]);
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_st_buffile_close_try(bf: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2BlReq::default().with_i32s([5, 4]).with_ptrs([bf]);
    unsafe { bl_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_st_buffile_close_slot(slot: *mut *mut c_void, unwind: bool) {
    let mut r = SiftF2BlReq::default()
        .with_i32s([2, 6, i32::from(unwind)])
        .with_ptrs([slot.cast()]);
    unsafe { bl_fast(1, &mut r) };
}

pub unsafe fn sift_r3_st_buffile_read_try(
    bf: *mut c_void,
    dst: *mut c_void,
    len: usize,
    got_out: *mut usize,
) -> Result<(), sift_host::SiftError> {
    let mut r = SiftF2BlReq::default()
        .with_i32s([5, 5])
        .with_ptrs([bf, dst])
        .with_u64s([len as u64]);
    unsafe { crate::storage::build::bl_pg::bl_op_res(2, &mut r) }?;

    unsafe { *got_out = r.u64s[1] as usize };

    Ok(())
}

pub unsafe fn sift_r3_st_sb_enlarge_try(
    si: *mut CStringInfoData,
    need: c_int,
) -> Result<(), sift_host::SiftError> {
    let mut r = SiftF2BlReq::default()
        .with_i32s([5, 6, need])
        .with_ptrs([si.cast()]);
    unsafe { crate::storage::build::bl_pg::bl_op_res(2, &mut r) }
}

pub unsafe fn sift_r3_st_stats_set_cur(stats: *mut c_void) {
    let mut r = SiftF2BlReq::default().with_i32s([2, 7]).with_ptrs([stats]);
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
    let mut r = SiftF2BlReq::default()
        .with_i32s([2, 10, field_id])
        .with_u64s([count]);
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
    let mut r = SiftF2BlReq::default().with_i32s([2, 12]);
    unsafe { bl_fast(1, &mut r) };
    r.i32s[2] != 0
}

pub use crate::f2::storage::build::core::pg_build::sift_r3_bld_gate_write_try as sift_r3_st_gate_build_write_try;

pub unsafe fn sift_r3_st_phase_visit(which: c_int) {
    unsafe { bl_phase_visit(0, which) };
}
