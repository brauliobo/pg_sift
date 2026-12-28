//! Pure-Rust parallel build, stage, and concurrent validation PG leaf wrappers
//! replacing `src/host_pg/f2_build_pg{,_stage,_validate}.c`.
use crate::f2::storage::abi::granule::CStringInfoData;
use crate::f2::storage::build::bl::{BuildIndex, BuildMetadata, bl_phase_visit};
use crate::f2::storage::build::core::par::{CParLeader, CParMember, CParWorker};
use crate::f2::storage::build::core::stage_abi::CF2Stage;
use crate::f2::storage::build::core::{CBuildRange, CBuildRangeOut};
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::{HostBufFile, HostRel, HostSnap, PgDsaArea, SiftErrBuf, SiftStatus};
/* ---- `build_ffi/par/mod.rs` hooks ---- */
pub unsafe fn sift_r3_par_workers_info_try(
    heap: *mut HostRel,
    info: *mut sift_abi::PgIndexInfo,
    req_out: &mut c_int,
    blocks_out: &mut u32,
    tuples_out: &mut f64,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        index: info.cast(),
        ..BuildIndex::new(0, 0, heap.cast())
    };
    unsafe { r.parallel_result() }?;
    (*req_out, *blocks_out, *tuples_out) = (r.result_code, r.oid, r.rows_estimate);
    Ok(())
}
pub unsafe fn sift_r3_par_worker_number() -> c_int {
    let mut r = sift_pg_base::req!(BuildMetadata; kind: 1, mode: 5);
    unsafe { r.inspect() };
    r.result_code
}
pub unsafe fn sift_r3_par_pcxt_nworkers(pcxt: *const sift_abi::handles::ParallelContext) -> c_int {
    let mut r = BuildMetadata::new(1, 6, pcxt.cast_mut().cast());
    unsafe { r.inspect() };
    r.result_code
}
pub unsafe fn sift_r3_par_pcxt_seg(pcxt: *const sift_abi::handles::ParallelContext) -> *mut c_void {
    let mut r = BuildMetadata::new(1, 6, pcxt.cast_mut().cast());
    unsafe { r.inspect() };
    r.info.cast()
}
pub unsafe fn sift_r3_par_spin_init(lock: &mut u8) {
    let mut r = BuildMetadata::new(2, 0, core::ptr::from_mut(lock).cast());
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_par_spin_acquire(lock: &mut u8) {
    let mut r = BuildMetadata::new(2, 1, core::ptr::from_mut(lock).cast());
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_par_spin_release(lock: &mut u8) {
    let mut r = BuildMetadata::new(2, 2, core::ptr::from_mut(lock).cast());
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_par_add_worker_batches(sh_slot: &mut c_int) {
    let mut r = BuildMetadata::new(1, 7, core::ptr::from_mut(sh_slot).cast());
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_par_merge_worker_batches(sh_val: c_int) {
    let mut r = sift_pg_base::req!(BuildMetadata; kind: 1, mode: 8, result_code: sh_val);
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_par_set_col_workers(n: c_int) {
    let mut r = sift_pg_base::req!(BuildMetadata; kind: 1, mode: 9, result_code: n);
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_par_tuplesort_est(np: c_int) -> usize {
    let mut r = sift_pg_base::req!(BuildMetadata; kind: 1, mode: 10, result_code: np);
    unsafe { r.inspect() };
    r.value as usize
}
pub unsafe fn sift_r3_par_scan_est_try(
    heap: *mut HostRel,
    snap: *mut HostSnap,
    out: &mut usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        index: snap.cast(),
        ..BuildIndex::new(0, 1, heap.cast())
    };
    let st = unsafe { r.parallel(err) };
    if st == SiftStatus::Ok {
        *out = r.value as usize;
    }
    st
}
pub unsafe fn sift_r3_par_dsa_min_size() -> usize {
    let mut r = sift_pg_base::req!(BuildMetadata; kind: 1, mode: 11);
    unsafe { r.inspect() };
    r.value as usize
}
pub unsafe fn sift_r3_par_bulk_file_private(index: *mut HostRel) -> bool {
    let mut r = BuildMetadata::new(1, 12, index.cast());
    unsafe { r.inspect() };
    r.result_code != 0
}
pub unsafe fn sift_r3_par_common_init(
    common: *mut u8,
    heap: *mut HostRel,
    index: *mut HostRel,
    concurrent: bool,
) {
    let mut r = BuildMetadata {
        result_code: i32::from(concurrent),
        info: heap.cast(),
        descriptor: index.cast(),
        ..BuildMetadata::new(1, 13, common.cast())
    };
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_par_barrier_init(bar: *mut u8) {
    let mut r = BuildMetadata::new(1, 14, bar.cast());
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_par_barrier_await_try(
    member: &mut CParMember,
    np: c_int,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        result_code: np,
        ..BuildIndex::new(1, 0, core::ptr::from_mut(member).cast())
    };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_barrier_lead_try(
    member: &mut CParMember,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex::new(1, 1, core::ptr::from_mut(member).cast());
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_barrier_arrive_try(
    member: *mut CParMember,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let mut request = BuildIndex::new(1, 2, member.cast());
            let status = request.parallel(err);
            if status.is_ok() {
                *ok_out = request.result_code != 0;
            }
            status
        }
    }
}
pub unsafe fn sift_r3_par_stage_dsa_tranche_try(
    out: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        {
            let mut request = sift_pg_base::req!(BuildIndex; kind: 1, mode: 3);
            let status = request.parallel(err);
            if status.is_ok() {
                *out = request.result_code;
            }
            status
        }
    }
}
pub unsafe fn sift_r3_par_commit_tranche_try(out: &mut c_int, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        {
            let mut request = sift_pg_base::req!(BuildIndex; kind: 1, mode: 4);
            let status = request.parallel(err);
            if status.is_ok() {
                *out = request.result_code;
            }
            status
        }
    }
}
pub unsafe fn sift_r3_par_tranche_register(id: c_int, is_dsa: bool) {
    let mut r = sift_pg_base::req!(BuildMetadata; kind: 1, mode: 15, result_code: id, count: i32::from(is_dsa));
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_par_fileset_init_try(
    fs: *mut u8,
    seg: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        index: seg.cast(),
        ..BuildIndex::new(2, 0, fs.cast())
    };
    unsafe { r.parallel(err) }
}
pub unsafe fn sift_r3_par_fileset_attach_try(
    fs: *mut u8,
    seg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        index: seg.cast(),
        ..BuildIndex::new(2, 1, fs.cast())
    };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_dsa_create_in_place_try(
    place: *mut c_void,
    sz: usize,
    tranche: c_int,
    seg: *mut c_void,
    init_seg: usize,
    max_seg: usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        result_code: tranche,
        index: seg.cast(),
        value: sz as u64,
        size: init_seg as u64,
        offset: max_seg as u64,
        ..BuildIndex::new(2, 2, place.cast())
    };
    unsafe { r.parallel(err) }
}
pub unsafe fn sift_r3_par_dsa_attach_in_place_try(
    place: *mut c_void,
    seg: *mut c_void,
    out: &mut *mut PgDsaArea,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        index: seg.cast(),
        ..BuildIndex::new(2, 3, place.cast())
    };
    unsafe { r.parallel_result() }?;
    *out = r.info.cast();
    Ok(())
}
pub unsafe fn sift_r3_par_dsa_detach(dsa: *mut PgDsaArea) {
    let mut r = BuildMetadata::new(1, 16, dsa.cast());
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_par_init_scan_try(
    heap: *mut HostRel,
    pscan: *mut c_void,
    snap: *mut HostSnap,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        index: pscan.cast(),
        info: snap.cast(),
        ..BuildIndex::new(0, 2, heap.cast())
    };
    unsafe { r.parallel(err) }
}
pub unsafe fn sift_r3_par_tuplesort_init_try(
    ss: *mut c_void,
    np: c_int,
    seg: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        result_code: np,
        index: seg.cast(),
        ..BuildIndex::new(2, 4, ss.cast())
    };
    unsafe { r.parallel(err) }
}
pub unsafe fn sift_r3_par_tuplesort_attach_try(
    ss: *mut c_void,
    seg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        index: seg.cast(),
        ..BuildIndex::new(2, 5, ss.cast())
    };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_beginscan_parallel_try(
    heap: *mut HostRel,
    pscan: *mut c_void,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        index: pscan.cast(),
        ..BuildIndex::new(0, 3, heap.cast())
    };
    unsafe { r.parallel_result() }?;
    *out = r.info.cast();
    Ok(())
}
pub unsafe fn sift_r3_par_enter_try(
    concurrent: bool,
    out: &mut *mut CParLeader,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = sift_pg_base::req!(BuildIndex; kind: 3, result_code: i32::from(concurrent));
    let st = unsafe { r.parallel(err) };
    if st == SiftStatus::Ok {
        *out = r.heap.cast();
    }
    st
}
pub unsafe fn sift_r3_par_setup_try(
    ldr: *mut CParLeader,
    nworkers: c_int,
    shared_sz: usize,
    parts_sz: usize,
    snap: *mut HostSnap,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        index: snap.cast(),
        ..BuildIndex::new(3, 1, ldr.cast())
    };
    r.result_code = nworkers;
    r.value = shared_sz as u64;
    r.size = parts_sz as u64;
    unsafe { r.parallel_result() }?;
    *ok_out = r.count != 0;
    Ok(())
}
pub unsafe fn sift_r3_par_launch_try(
    ldr: *mut CParLeader,
    index: *mut HostRel,
    nworkers: c_int,
    phase: *mut CParMember,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        index: index.cast(),
        ..BuildIndex::new(3, 2, ldr.cast())
    };
    r.result_code = nworkers;
    r.info = phase.cast();
    unsafe { r.parallel_result() }?;
    *ok_out = r.count != 0;
    Ok(())
}
pub unsafe fn sift_r3_par_wait_try(ldr: *mut CParLeader, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = BuildIndex::new(3, 3, ldr.cast());
    unsafe { r.parallel(err) }
}
pub unsafe fn sift_r3_par_fuse_share_try(
    fz: *mut c_void,
    at: *mut c_void,
    fs: *mut u8,
    pcxt: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        index: at.cast(),
        info: fs.cast(),
        state: pcxt.cast(),
        ..BuildIndex::new(4, 0, fz.cast())
    };
    unsafe { r.parallel(err) }
}
pub unsafe fn sift_r3_par_fuse_par_leader_try(
    fz: *mut c_void,
    fs: *mut u8,
    dsa: *mut PgDsaArea,
    splits: *const CBuildRange,
    rout: *const CBuildRangeOut,
    nranges: c_int,
    concurrent: bool,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        result_code: nranges,
        count: i32::from(concurrent),
        index: fs.cast(),
        info: dsa.cast(),
        state: splits.cast_mut().cast(),
        slot: rout.cast_mut().cast(),
        ..BuildIndex::new(4, 1, fz.cast())
    };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_fuse_par_worker_try(
    at: *mut c_void,
    fs: *mut u8,
    dsa: *mut PgDsaArea,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        index: fs.cast(),
        info: dsa.cast(),
        ..BuildIndex::new(4, 2, at.cast())
    };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_fuse_par_cleanup_try(
    at: *mut c_void,
    dsa: *mut PgDsaArea,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        index: dsa.cast(),
        ..BuildIndex::new(4, 3, at.cast())
    };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_worker_begin_try(
    w: *mut CParWorker,
    toc: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        index: toc.cast(),
        ..BuildIndex::new(3, 4, w.cast())
    };
    unsafe { r.parallel(err) }
}
pub unsafe fn sift_r3_par_worker_enter_globals(
    index: *mut HostRel,
    file_private: bool,
    outer_b: &mut u32,
    outer_bulk: &mut u32,
) {
    let mut r = BuildMetadata {
        result_code: i32::from(file_private),
        ..BuildMetadata::new(1, 17, index.cast())
    };
    unsafe { r.inspect() };
    *outer_b = r.oid;
    *outer_bulk = r.block;
}
pub unsafe fn sift_r3_par_worker_leave_globals(outer_b: u32, outer_bulk: u32) {
    let mut r =
        sift_pg_base::req!(BuildMetadata; kind: 1, mode: 18, oid: outer_b, block: outer_bulk);
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_par_worker_register_abort(bs: *mut sift_abi::HostF2Build) {
    let mut r = BuildMetadata::new(1, 19, bs.cast());
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_par_worker_clear_abort() {
    let mut r = sift_pg_base::req!(BuildMetadata; kind: 1, mode: 20);
    unsafe { r.inspect() };
}
/* ---- `build_ffi/stage_abi.rs` hooks ---- */
pub unsafe fn sift_r3_st_max_safe_fds() -> c_int {
    let mut r = sift_pg_base::req!(BuildMetadata; kind: 2, mode: 5);
    unsafe { r.inspect() };
    r.result_code
}
pub unsafe fn sift_r3_st_dsa_alloc0_try(
    dsa: *mut PgDsaArea,
    bytes: usize,
    out: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        value: bytes as u64,
        ..BuildIndex::new(6, 1, dsa.cast())
    };
    let st = unsafe { r.build(err) };
    if st == SiftStatus::Ok {
        *out = r.value;
    }
    st
}
pub unsafe fn sift_r3_st_dsa_alloc_no_oom_try(
    dsa: *mut PgDsaArea,
    bytes: usize,
    out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        value: bytes as u64,
        ..BuildIndex::new(6, 2, dsa.cast())
    };
    unsafe { r.build_result() }?;
    *out = r.value;
    Ok(())
}
pub unsafe fn sift_r3_st_buffile_create_fileset_try(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
    out: &mut *mut HostBufFile,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex {
        index: name.cast_mut().cast(),
        ..BuildIndex::new(5, 0, fs.cast())
    };
    let st = unsafe { r.parallel(err) };
    if st == SiftStatus::Ok {
        *out = r.info.cast();
    }
    st
}
pub unsafe fn sift_r3_st_buffile_open_fileset_try(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
    out: &mut *mut HostBufFile,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        index: name.cast_mut().cast(),
        ..BuildIndex::new(5, 1, fs.cast())
    };
    unsafe { r.parallel_result() }?;
    *out = r.info.cast();
    Ok(())
}
pub unsafe fn sift_r3_st_buffile_delete_fileset_try(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        index: name.cast_mut().cast(),
        ..BuildIndex::new(5, 2, fs.cast())
    };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_st_buffile_export_close_try(
    bf: *mut HostBufFile,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex::new(5, 3, bf.cast());
    unsafe { r.parallel(err) }
}
pub unsafe fn sift_r3_st_buffile_close_try(
    bf: *mut HostBufFile,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = BuildIndex::new(5, 4, bf.cast());
    unsafe { r.parallel(err) }
}
pub unsafe fn sift_r3_st_buffile_close_slot(slot: *mut *mut HostBufFile, unwind: bool) {
    let mut r = BuildMetadata {
        result_code: i32::from(unwind),
        ..BuildMetadata::new(2, 6, slot.cast())
    };
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_st_buffile_read_try(
    bf: *mut HostBufFile,
    dst: *mut u8,
    len: usize,
    got_out: &mut usize,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        index: dst.cast(),
        value: len as u64,
        ..BuildIndex::new(5, 5, bf.cast())
    };
    unsafe { r.parallel_result() }?;
    *got_out = r.size as usize;
    Ok(())
}
pub unsafe fn sift_r3_st_sb_enlarge_try(
    si: *mut CStringInfoData,
    need: c_int,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex {
        result_code: need,
        ..BuildIndex::new(5, 6, si.cast())
    };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_st_stats_set_cur(stats: *mut sift_abi::handles::SiftAggScanStats) {
    let mut r = BuildMetadata::new(2, 7, stats.cast());
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_st_stats_add_pool(st: *const CF2Stage, delta: i64) {
    #[cfg(feature = "testing")]
    {
        let stats = unsafe { (*st).stats };
        if stats.is_null() {
            return;
        }
        let cur_a = unsafe { &*stats.cast::<AtomicU64>() };
        let peak_a = unsafe { &*stats.byte_add(8).cast::<AtomicU64>() };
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
    let mut r =
        sift_pg_base::req!(BuildMetadata; kind: 2, mode: 10, result_code: field_id, value: count);
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_st_stats_first_claim(st: *const CF2Stage, part: u64) {
    #[cfg(feature = "testing")]
    {
        let stats = unsafe { (*st).stats };
        if !stats.is_null() {
            unsafe { &*stats.byte_add(112).cast::<AtomicU64>() }.store(part, Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = (st, part);
}
pub unsafe fn sift_r3_st_in_validation() -> bool {
    let mut r = sift_pg_base::req!(BuildMetadata; kind: 2, mode: 12);
    unsafe { r.inspect() };
    r.result_code != 0
}
pub use crate::f2::storage::build::core::pg::build::sift_r3_bld_gate_write_try as sift_r3_st_gate_build_write_try;
pub unsafe fn sift_r3_st_phase_visit(which: c_int) {
    unsafe { bl_phase_visit(0, which) };
}
