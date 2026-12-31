//! Pure-Rust parallel build, stage, and concurrent validation PG leaf wrappers
//! replacing `src/host_pg/f2_build_pg{,_stage,_validate}.c`.
use crate::f2::storage::abi::granule::CStringInfoData;
use crate::f2::storage::build::bl::{
    BuildIndex, bl_phase_visit, sift_bl_buffile_close_slot, sift_bl_dsa_min_size, sift_bl_max_safe_fds,
    sift_bl_par_add_worker_batches, sift_bl_par_merge_worker_batches, sift_bl_par_set_col_workers,
    sift_bl_set_col_building, sift_bl_spin_acquire, sift_bl_spin_init, sift_bl_spin_release,
    sift_bl_stage_in_validation, sift_bl_stage_stats_add, sift_bl_stage_stats_set_cur, sift_bl_tuplesort_est,
    sift_bl_worker_abort_set,
};
use crate::f2::storage::build::core::par::{CParLeader, CParMember, CParWorker};
use crate::f2::storage::build::core::stage_abi::CF2Stage;
use crate::f2::storage::build::core::{CBuildRange, CBuildRangeOut};
use crate::f2::storage::compact::runner::par_api::CSiftParCommon;
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::{HostBufFile, HostRel, HostSnap, PgDsaArea};
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::externs::sift_pg_tranche_register;
/* ---- `build_ffi/par/mod.rs` hooks ---- */
pub unsafe fn sift_r3_par_workers_info_try(
    heap: &HostRel,
    info: *mut sift_abi::PgIndexInfo,
    req_out: &mut c_int,
    blocks_out: &mut u32,
    tuples_out: &mut f64,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex { index: info.cast(), ..BuildIndex::new(0, 0, heap.as_ptr()) };
    unsafe { r.parallel_result() }?;
    (*req_out, *blocks_out, *tuples_out) = (r.result_code, r.oid, r.rows_estimate);
    Ok(())
}
pub unsafe fn sift_r3_par_worker_number() -> c_int {
    unsafe { sift_pg_sys::pg::ParallelWorkerNumber }
}
pub unsafe fn sift_r3_par_pcxt_nworkers(pcxt: *const sift_pg_sys::pg::ParallelContext) -> c_int {
    unsafe { (*pcxt).nworkers_launched }
}
pub unsafe fn sift_r3_par_pcxt_seg(pcxt: *const sift_pg_sys::pg::ParallelContext) -> *mut c_void {
    unsafe { (*pcxt).seg.cast() }
}
pub unsafe fn sift_r3_par_spin_init(lock: &mut u8) {
    unsafe { sift_bl_spin_init(core::ptr::from_mut(lock)) };
}
pub unsafe fn sift_r3_par_spin_acquire(lock: &mut u8) {
    unsafe { sift_bl_spin_acquire(core::ptr::from_mut(lock)) };
}
pub unsafe fn sift_r3_par_spin_release(lock: &mut u8) {
    unsafe { sift_bl_spin_release(core::ptr::from_mut(lock)) };
}
pub unsafe fn sift_r3_par_add_worker_batches(sh_slot: &mut c_int) {
    unsafe { sift_bl_par_add_worker_batches(core::ptr::from_mut(sh_slot)) };
}
pub unsafe fn sift_r3_par_merge_worker_batches(sh_val: c_int) {
    unsafe { sift_bl_par_merge_worker_batches(sh_val) };
}
pub unsafe fn sift_r3_par_set_col_workers(n: c_int) {
    unsafe { sift_bl_par_set_col_workers(n) };
}
pub unsafe fn sift_r3_par_tuplesort_est(np: c_int) -> Result<usize, SiftError> {
    let mut size = 0;
    crate::guard::call_host(|err| unsafe { sift_bl_tuplesort_est(np, &mut size, err) })?;
    Ok(size)
}
pub unsafe fn sift_r3_par_scan_est_try(heap: &HostRel, snap: *mut HostSnap) -> Result<usize, SiftError> {
    let mut r = BuildIndex { index: snap.cast(), ..BuildIndex::new(0, 1, heap.as_ptr()) };
    unsafe { r.parallel_result()? };
    Ok(r.value as usize)
}
pub unsafe fn sift_r3_par_dsa_min_size() -> usize {
    unsafe { sift_bl_dsa_min_size() }
}
pub unsafe fn sift_r3_par_bulk_file_private(index: &HostRel) -> bool {
    unsafe { crate::f2::manifest::rt::bulk::sift_bulk_run_file_private(index.as_ptr()) }
}
pub unsafe fn sift_r3_par_common_init(common: *mut u8, heap: &HostRel, index: &HostRel, concurrent: bool) {
    unsafe {
        common.cast::<CSiftParCommon>().write(CSiftParCommon {
            heaprelid: heap.oid(),
            indexrelid: index.oid(),
            isconcurrent: concurrent,
            _rest: [0; 35],
        });
    }
}
pub unsafe fn sift_r3_par_barrier_init(bar: *mut u8) {
    unsafe { crate::host::sift_par_barrier_init(bar.cast()) };
}
pub unsafe fn sift_r3_par_barrier_await_try(member: &mut CParMember, np: c_int) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex { result_code: np, ..BuildIndex::new(1, 0, core::ptr::from_mut(member)) };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_barrier_lead_try(member: &mut CParMember) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex::new(1, 1, core::ptr::from_mut(member));
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_barrier_arrive_try(member: *mut CParMember) -> Result<bool, SiftError> {
    let mut r = BuildIndex::new(1, 2, member);
    unsafe { r.parallel_result()? };
    Ok(r.result_code != 0)
}
pub unsafe fn sift_r3_par_stage_dsa_tranche_try() -> Result<c_int, SiftError> {
    let mut r = BuildIndex::op(1, 3);
    unsafe { r.parallel_result()? };
    Ok(r.result_code)
}
pub unsafe fn sift_r3_par_commit_tranche_try() -> Result<c_int, SiftError> {
    let mut r = BuildIndex::op(1, 4);
    unsafe { r.parallel_result()? };
    Ok(r.result_code)
}
pub unsafe fn sift_r3_par_tranche_register(id: c_int, is_dsa: bool) {
    let name = if is_dsa { c"sift_f2_build_dsa" } else { c"sift_f2_build_commit" };
    unsafe { sift_pg_tranche_register(id, name.as_ptr()) };
}
pub unsafe fn sift_r3_par_fileset_init_try(fs: *mut u8, seg: *mut c_void) -> Result<(), SiftError> {
    let mut r = BuildIndex { index: seg.cast(), ..BuildIndex::new(2, 0, fs) };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_fileset_attach_try(fs: *mut u8, seg: *mut c_void) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex { index: seg.cast(), ..BuildIndex::new(2, 1, fs) };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_dsa_create_in_place_try(
    place: *mut c_void,
    sz: usize,
    tranche: c_int,
    seg: *mut c_void,
    init_seg: usize,
    max_seg: usize,
) -> Result<(), SiftError> {
    let mut r = BuildIndex {
        result_code: tranche,
        index: seg.cast(),
        value: sz as u64,
        size: init_seg as u64,
        offset: max_seg as u64,
        ..BuildIndex::new(2, 2, place)
    };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_dsa_attach_in_place_try(
    place: *mut c_void,
    seg: *mut c_void,
    out: &mut *mut PgDsaArea,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex { index: seg.cast(), ..BuildIndex::new(2, 3, place) };
    unsafe { r.parallel_result() }?;
    *out = r.info.cast();
    Ok(())
}
pub unsafe fn sift_r3_par_dsa_detach(dsa: *mut PgDsaArea) {
    unsafe { sift_pg_sys::pg::dsa_detach(dsa.cast()) };
}
pub unsafe fn sift_r3_par_init_scan_try(
    heap: &HostRel,
    pscan: *mut c_void,
    snap: *mut HostSnap,
) -> Result<(), SiftError> {
    let mut r = BuildIndex { index: pscan.cast(), info: snap.cast(), ..BuildIndex::new(0, 2, heap.as_ptr()) };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_tuplesort_init_try(ss: *mut c_void, np: c_int, seg: *mut c_void) -> Result<(), SiftError> {
    let mut r = BuildIndex { result_code: np, index: seg.cast(), ..BuildIndex::new(2, 4, ss) };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_tuplesort_attach_try(ss: *mut c_void, seg: *mut c_void) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex { index: seg.cast(), ..BuildIndex::new(2, 5, ss) };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_beginscan_parallel_try(
    heap: &HostRel,
    pscan: *mut c_void,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex { index: pscan.cast(), ..BuildIndex::new(0, 3, heap.as_ptr()) };
    unsafe { r.parallel_result() }?;
    *out = r.info.cast();
    Ok(())
}
pub unsafe fn sift_r3_par_enter_try(concurrent: bool) -> Result<*mut CParLeader, SiftError> {
    let mut r = BuildIndex { kind: 3, result_code: i32::from(concurrent), ..Default::default() };
    unsafe { r.parallel_result()? };
    Ok(r.heap.cast())
}
pub unsafe fn sift_r3_par_setup_try(
    ldr: *mut CParLeader,
    nworkers: c_int,
    shared_sz: usize,
    parts_sz: usize,
    snap: *mut HostSnap,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex { index: snap.cast(), ..BuildIndex::new(3, 1, ldr) };
    r.result_code = nworkers;
    r.value = shared_sz as u64;
    r.size = parts_sz as u64;
    unsafe { r.parallel_result() }?;
    *ok_out = r.count != 0;
    Ok(())
}
pub unsafe fn sift_r3_par_launch_try(
    ldr: *mut CParLeader,
    index: &HostRel,
    nworkers: c_int,
    phase: *mut CParMember,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex { index: index.as_ptr().cast(), ..BuildIndex::new(3, 2, ldr) };
    r.result_code = nworkers;
    r.info = phase.cast();
    unsafe { r.parallel_result() }?;
    *ok_out = r.count != 0;
    Ok(())
}
pub unsafe fn sift_r3_par_wait_try(ldr: *mut CParLeader) -> Result<(), SiftError> {
    unsafe { BuildIndex::new(3, 3, ldr).parallel_result() }
}
pub unsafe fn sift_r3_par_fuse_share_try(
    fz: *mut c_void,
    at: *mut c_void,
    fs: *mut u8,
    pcxt: *mut c_void,
) -> Result<(), SiftError> {
    let mut r = BuildIndex { index: at.cast(), info: fs.cast(), state: pcxt.cast(), ..BuildIndex::new(4, 0, fz) };
    unsafe { r.parallel_result() }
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
        state: crate::host::input_ptr(splits),
        slot: crate::host::input_ptr(rout),
        ..BuildIndex::new(4, 1, fz)
    };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_fuse_par_worker_try(
    at: *mut c_void,
    fs: *mut u8,
    dsa: *mut PgDsaArea,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex { index: fs.cast(), info: dsa.cast(), ..BuildIndex::new(4, 2, at) };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_fuse_par_cleanup_try(
    at: *mut c_void,
    dsa: *mut PgDsaArea,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex { index: dsa.cast(), ..BuildIndex::new(4, 3, at) };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_worker_begin_try(w: *mut CParWorker, toc: *mut c_void) -> Result<(), SiftError> {
    let mut r = BuildIndex { index: toc.cast(), ..BuildIndex::new(3, 4, w) };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_par_worker_enter_globals(
    index: &HostRel,
    file_private: bool,
    outer_b: &mut u32,
    outer_bulk: &mut u32,
) {
    let oid = index.oid();
    unsafe {
        *outer_b = sift_bl_set_col_building(oid);
        *outer_bulk = crate::f2::manifest::rt::bulk::sift_bulk_run_set_building(if file_private { oid } else { 0 });
    }
}
pub unsafe fn sift_r3_par_worker_leave_globals(outer_b: u32, outer_bulk: u32) {
    unsafe {
        let _ = crate::f2::manifest::rt::bulk::sift_bulk_run_set_building(outer_bulk);
        let _ = sift_bl_set_col_building(outer_b);
    }
}
pub unsafe fn sift_r3_par_worker_register_abort(bs: &sift_abi::HostF2Build) -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_worker_abort_set(bs.as_ptr(), err) })
}
pub unsafe fn sift_r3_par_worker_clear_abort() -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_worker_abort_set(core::ptr::null_mut(), err) })
}
/* ---- `build_ffi/stage_abi.rs` hooks ---- */
pub unsafe fn sift_r3_st_max_safe_fds() -> c_int {
    unsafe { sift_bl_max_safe_fds() }
}
pub unsafe fn sift_r3_st_dsa_alloc0_try(dsa: *mut PgDsaArea, bytes: usize) -> Result<u64, SiftError> {
    let mut r = BuildIndex { value: bytes as u64, ..BuildIndex::new(6, 1, dsa) };
    unsafe { r.build_result()? };
    Ok(r.value)
}
pub unsafe fn sift_r3_st_dsa_alloc_no_oom_try(
    dsa: *mut PgDsaArea,
    bytes: usize,
    out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex { value: bytes as u64, ..BuildIndex::new(6, 2, dsa) };
    unsafe { r.build_result() }?;
    *out = r.value;
    Ok(())
}
pub unsafe fn sift_r3_st_buffile_create_fileset_try(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
) -> Result<*mut HostBufFile, SiftError> {
    let mut r = BuildIndex { index: crate::host::input_ptr(name), ..BuildIndex::new(5, 0, fs) };
    unsafe { r.parallel_result()? };
    Ok(r.info.cast())
}
pub unsafe fn sift_r3_st_buffile_open_fileset_try(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
    out: &mut *mut HostBufFile,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex { index: crate::host::input_ptr(name), ..BuildIndex::new(5, 1, fs) };
    unsafe { r.parallel_result() }?;
    *out = r.info.cast();
    Ok(())
}
pub unsafe fn sift_r3_st_buffile_delete_fileset_try(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex { index: crate::host::input_ptr(name), ..BuildIndex::new(5, 2, fs) };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_st_buffile_export_close_try(bf: &HostBufFile) -> Result<(), SiftError> {
    unsafe { BuildIndex::new(5, 3, bf.as_ptr()).parallel_result() }
}
pub unsafe fn sift_r3_st_buffile_close_try(bf: &HostBufFile) -> Result<(), SiftError> {
    unsafe { BuildIndex::new(5, 4, bf.as_ptr()).parallel_result() }
}
pub unsafe fn sift_r3_st_buffile_close_slot(slot: *mut *mut HostBufFile, unwind: bool) -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_buffile_close_slot(slot, unwind, err) })
}
pub unsafe fn sift_r3_st_buffile_read_try(
    bf: &HostBufFile,
    dst: *mut u8,
    len: usize,
    got_out: &mut usize,
) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex { index: dst.cast(), value: len as u64, ..BuildIndex::new(5, 5, bf.as_ptr()) };
    unsafe { r.parallel_result() }?;
    *got_out = r.size as usize;
    Ok(())
}
pub unsafe fn sift_r3_st_sb_enlarge_try(si: *mut CStringInfoData, need: c_int) -> Result<(), sift_host::SiftError> {
    let mut r = BuildIndex { result_code: need, ..BuildIndex::new(5, 6, si) };
    unsafe { r.parallel_result() }
}
pub unsafe fn sift_r3_st_stats_set_cur(stats: *mut sift_abi::handles::SiftAggScanStats) {
    unsafe { sift_bl_stage_stats_set_cur(stats) };
}
pub unsafe fn sift_r3_st_stats_add_pool(st: *const CF2Stage, delta: i64) {
    #[cfg(feature = "testing")]
    {
        let stats = unsafe { (*st).stats };
        if stats.is_null() {
            return;
        }
        let cur_a = unsafe { &*stats.cast::<AtomicU64>() };
        let peak_a = unsafe { &*stats.cast::<AtomicU64>().add(1) };
        let cur = if delta >= 0 {
            cur_a.fetch_add(delta as u64, Ordering::Relaxed).wrapping_add(delta as u64)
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
) -> Result<(), SiftError> {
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
            unsafe { sift_r3_st_stats_add(6, bytes)? };
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = (st, bytes, files, slices, check_val);
    Ok(())
}
pub unsafe fn sift_r3_st_stats_add(field_id: c_int, count: u64) -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_stage_stats_add(field_id, count, err) })
}
pub unsafe fn sift_r3_st_stats_first_claim(st: *const CF2Stage, part: u64) {
    #[cfg(feature = "testing")]
    {
        let stats = unsafe { (*st).stats };
        if !stats.is_null() {
            unsafe { &*stats.cast::<AtomicU64>().add(14) }.store(part, Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = (st, part);
}
pub unsafe fn sift_r3_st_in_validation() -> bool {
    unsafe { sift_bl_stage_in_validation() }
}
pub use crate::f2::storage::build::core::pg::build::sift_r3_bld_gate_write_try as sift_r3_st_gate_build_write_try;
pub unsafe fn sift_r3_st_phase_visit(which: c_int) {
    unsafe { bl_phase_visit(0, which) };
}
