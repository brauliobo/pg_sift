//! Pure-Rust parallel build, stage, and concurrent validation PG leaf wrappers
//! replacing `src/host_pg/f2_build_pg{,_stage,_validate}.c`.
use crate::f2::storage::abi::granule::CStringInfoData;
use crate::f2::storage::build::bl::{
    bl_phase_visit, sift_bl_buffile_close_slot, sift_bl_buffile_delete_fileset, sift_bl_buffile_export_close,
    sift_bl_buffile_open_fileset, sift_bl_dsa_min_size, sift_bl_max_safe_fds, sift_bl_par_add_worker_batches,
    sift_bl_par_beginscan, sift_bl_par_dsa_attach_in_place, sift_bl_par_dsa_create_in_place, sift_bl_par_init_scan,
    sift_bl_par_merge_worker_batches, sift_bl_par_scan_est, sift_bl_par_set_col_workers, sift_bl_par_tuplesort_attach,
    sift_bl_par_tuplesort_init, sift_bl_par_workers_info, sift_bl_set_col_building, sift_bl_shared_fileset_fs,
    sift_bl_spin_acquire, sift_bl_spin_init, sift_bl_spin_release, sift_bl_stage_in_validation,
    sift_bl_stage_stats_add, sift_bl_stage_stats_set_cur, sift_bl_tuplesort_est, sift_bl_wait_event_par_build,
    sift_bl_worker_abort_set,
};
use crate::f2::storage::build::core::par::{CParLeader, CParMember, CParWorker};
use crate::f2::storage::build::core::stage_abi::CF2Stage;
use crate::f2::storage::build::core::{CBuildRange, CBuildRangeOut};
use crate::f2::storage::compact::runner::par_api::CSiftParCommon;
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicI32, Ordering as AtomicOrdering};
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::{HostBufFile, HostRel, HostSnap, PgDsaArea};
use sift_host::SiftError;
use sift_pg_base::pg::externs::sift_pg_tranche_register;
use sift_pg_base::pg::{RelFields as _, guard};
use sift_pg_sys::pg;

static DSA_TRANCHE: AtomicI32 = AtomicI32::new(0);
static CMT_TRANCHE: AtomicI32 = AtomicI32::new(0);

fn cached_tranche(slot: &AtomicI32, name: &core::ffi::CStr) -> Result<c_int, SiftError> {
    let cur = slot.load(AtomicOrdering::Relaxed);
    if cur > 0 {
        return Ok(cur);
    }
    let tr = guard(|| unsafe { crate::host::sift_tranche_shared(name.as_ptr()) })?;
    slot.store(tr, AtomicOrdering::Relaxed);
    Ok(tr)
}

/* ---- `build_ffi/par/mod.rs` hooks ---- */
pub unsafe fn sift_r3_par_workers_info_try(
    heap: &HostRel,
    info: *mut sift_abi::PgIndexInfo,
    req_out: &mut c_int,
    blocks_out: &mut u32,
    tuples_out: &mut f64,
) -> Result<(), sift_host::SiftError> {
    crate::guard::call_host(|err| unsafe {
        sift_bl_par_workers_info(heap.as_ptr(), info, req_out, blocks_out, tuples_out, err)
    })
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
    let mut size = 0;
    crate::guard::call_host(|err| unsafe { sift_bl_par_scan_est(heap.as_ptr(), snap, &mut size, err) })?;
    Ok(size)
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
    Ok(guard(|| unsafe {
        crate::host::sift_par_barrier_await(core::ptr::from_mut(member).cast(), np, sift_bl_wait_event_par_build());
    })?)
}
pub unsafe fn sift_r3_par_barrier_lead_try(member: &mut CParMember) -> Result<(), sift_host::SiftError> {
    Ok(guard(|| unsafe {
        crate::host::sift_par_barrier_lead(core::ptr::from_mut(member).cast(), sift_bl_wait_event_par_build());
    })?)
}
pub unsafe fn sift_r3_par_barrier_arrive_try(member: *mut CParMember) -> Result<bool, SiftError> {
    Ok(guard(|| unsafe { crate::host::sift_par_barrier_arrive(member.cast(), sift_bl_wait_event_par_build()) })?)
}
pub unsafe fn sift_r3_par_stage_dsa_tranche_try() -> Result<c_int, SiftError> {
    cached_tranche(&DSA_TRANCHE, c"sift_f2_build_dsa")
}
pub unsafe fn sift_r3_par_commit_tranche_try() -> Result<c_int, SiftError> {
    cached_tranche(&CMT_TRANCHE, c"sift_f2_build_commit")
}
pub unsafe fn sift_r3_par_tranche_register(id: c_int, is_dsa: bool) {
    let name = if is_dsa { c"sift_f2_build_dsa" } else { c"sift_f2_build_commit" };
    unsafe { sift_pg_tranche_register(id, name.as_ptr()) };
}
pub unsafe fn sift_r3_par_fileset_init_try(fs: *mut u8, seg: *mut c_void) -> Result<(), SiftError> {
    Ok(guard(|| unsafe { pg::SharedFileSetInit(fs.cast(), seg.cast()) })?)
}
pub unsafe fn sift_r3_par_fileset_attach_try(fs: *mut u8, seg: *mut c_void) -> Result<(), sift_host::SiftError> {
    Ok(guard(|| unsafe { pg::SharedFileSetAttach(fs.cast(), seg.cast()) })?)
}
pub unsafe fn sift_r3_par_dsa_create_in_place_try(
    place: *mut c_void,
    sz: usize,
    tranche: c_int,
    seg: *mut c_void,
    init_seg: usize,
    max_seg: usize,
) -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe {
        sift_bl_par_dsa_create_in_place(place, sz, tranche, seg, init_seg, max_seg, err)
    })
}
pub unsafe fn sift_r3_par_dsa_attach_in_place_try(
    place: *mut c_void,
    seg: *mut c_void,
    out: &mut *mut PgDsaArea,
) -> Result<(), sift_host::SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_par_dsa_attach_in_place(place, seg, out, err) })
}
pub unsafe fn sift_r3_par_dsa_detach(dsa: *mut PgDsaArea) {
    unsafe { sift_pg_sys::pg::dsa_detach(dsa.cast()) };
}
pub unsafe fn sift_r3_par_init_scan_try(
    heap: &HostRel,
    pscan: *mut c_void,
    snap: *mut HostSnap,
) -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_par_init_scan(heap.as_ptr(), pscan, snap, err) })
}
pub unsafe fn sift_r3_par_tuplesort_init_try(ss: *mut c_void, np: c_int, seg: *mut c_void) -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_par_tuplesort_init(ss, np, seg, err) })
}
pub unsafe fn sift_r3_par_tuplesort_attach_try(ss: *mut c_void, seg: *mut c_void) -> Result<(), sift_host::SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_par_tuplesort_attach(ss, seg, err) })
}
pub unsafe fn sift_r3_par_beginscan_parallel_try(
    heap: &HostRel,
    pscan: *mut c_void,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_par_beginscan(heap.as_ptr(), pscan, out, err) })
}
pub unsafe fn sift_r3_par_enter_try(concurrent: bool) -> Result<*mut CParLeader, SiftError> {
    Ok(guard(|| unsafe { crate::host::sift_par_enter(concurrent) })?.cast())
}
pub unsafe fn sift_r3_par_setup_try(
    ldr: *mut CParLeader,
    nworkers: c_int,
    shared_sz: usize,
    parts_sz: usize,
    snap: *mut HostSnap,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    *ok_out = guard(|| unsafe {
        crate::host::sift_par_setup(ldr.cast(), c"sift_f2_build_worker".as_ptr(), nworkers, shared_sz, parts_sz, snap)
    })?;
    Ok(())
}
pub unsafe fn sift_r3_par_launch_try(
    ldr: *mut CParLeader,
    index: &HostRel,
    nworkers: c_int,
    phase: *mut CParMember,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    *ok_out = guard(|| unsafe {
        crate::host::sift_par_launch(ldr.cast(), c"sift_col".as_ptr(), index.as_ptr(), nworkers, phase.cast())
    })?;
    Ok(())
}
pub unsafe fn sift_r3_par_wait_try(ldr: *mut CParLeader) -> Result<(), SiftError> {
    Ok(guard(|| unsafe { crate::host::sift_par_wait(ldr.cast()) })?)
}
pub unsafe fn sift_r3_par_fuse_share_try(
    fz: *mut c_void,
    at: *mut c_void,
    fs: *mut u8,
    pcxt: *mut c_void,
) -> Result<(), SiftError> {
    Ok(guard(|| unsafe {
        crate::host::sift_f2_scope_fuse_share(fz.cast(), at, sift_bl_shared_fileset_fs(fs.cast()), pcxt.cast());
    })?)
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
    Ok(guard(|| unsafe {
        crate::host::sift_f2_scope_fuse_par_leader(
            fz.cast(),
            fs.cast(),
            dsa,
            splits.cast(),
            rout.cast(),
            nranges,
            concurrent,
        );
    })?)
}
pub unsafe fn sift_r3_par_fuse_par_worker_try(
    at: *mut c_void,
    fs: *mut u8,
    dsa: *mut PgDsaArea,
) -> Result<(), sift_host::SiftError> {
    Ok(guard(|| unsafe { crate::host::sift_f2_scope_fuse_par_worker(at, fs.cast(), dsa) })?)
}
pub unsafe fn sift_r3_par_fuse_par_cleanup_try(
    at: *mut c_void,
    dsa: *mut PgDsaArea,
) -> Result<(), sift_host::SiftError> {
    Ok(guard(|| unsafe { crate::host::sift_f2_scope_fuse_par_cleanup(at, dsa) })?)
}
pub unsafe fn sift_r3_par_worker_begin_try(w: *mut CParWorker, toc: *mut c_void) -> Result<(), SiftError> {
    Ok(guard(|| unsafe { crate::host::sift_par_worker_begin(w.cast(), toc) })?)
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
    Ok(guard(|| unsafe { pg::dsa_allocate_extended(dsa.cast(), bytes, pg::DSA_ALLOC_ZERO as c_int) })?)
}
pub unsafe fn sift_r3_st_dsa_alloc_no_oom_try(
    dsa: *mut PgDsaArea,
    bytes: usize,
    out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    *out = guard(|| unsafe { pg::dsa_allocate_extended(dsa.cast(), bytes, pg::DSA_ALLOC_NO_OOM as c_int) })?;
    Ok(())
}
pub unsafe fn sift_r3_st_buffile_create_fileset_try(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
) -> Result<*mut HostBufFile, SiftError> {
    Ok(guard(|| unsafe { pg::BufFileCreateFileSet(sift_bl_shared_fileset_fs(fs.cast()), name) })?.cast())
}
pub unsafe fn sift_r3_st_buffile_open_fileset_try(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
    out: &mut *mut HostBufFile,
) -> Result<(), sift_host::SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_buffile_open_fileset(fs, name, out, err) })
}
pub unsafe fn sift_r3_st_buffile_delete_fileset_try(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
) -> Result<(), sift_host::SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_buffile_delete_fileset(fs, name, err) })
}
pub unsafe fn sift_r3_st_buffile_export_close_try(bf: &HostBufFile) -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_buffile_export_close(bf.as_ptr(), err) })
}
pub unsafe fn sift_r3_st_buffile_close_try(bf: &HostBufFile) -> Result<(), SiftError> {
    Ok(guard(|| unsafe { pg::BufFileClose(bf.as_ptr().cast()) })?)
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
    *got_out = guard(|| unsafe { pg::BufFileRead(bf.as_ptr().cast(), dst.cast(), len) })?;
    Ok(())
}
pub unsafe fn sift_r3_st_sb_enlarge_try(si: *mut CStringInfoData, need: c_int) -> Result<(), sift_host::SiftError> {
    Ok(guard(|| unsafe { pg::enlargeStringInfo(si.cast(), need) })?)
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
