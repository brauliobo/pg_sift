//! Pure-Rust parallel build, stage, and concurrent validation PG leaf wrappers
//! replacing `src/host_pg/f2_build_pg{,_stage,_validate}.c`.
use crate::f2::storage::build::bl::{
    sift_bl_par_add_worker_batches, sift_bl_par_beginscan, sift_bl_par_init_scan, sift_bl_par_merge_worker_batches,
    sift_bl_par_scan_est, sift_bl_par_set_col_workers, sift_bl_par_tuplesort_attach, sift_bl_par_tuplesort_init,
    sift_bl_par_workers_info, sift_bl_set_col_building, sift_bl_spin_acquire, sift_bl_spin_init, sift_bl_spin_release,
    sift_bl_stage_stats_set_cur, sift_bl_tuplesort_est, sift_bl_wait_event_par_build,
};
use crate::f2::storage::build::core::par::{CParLeader, CParMember, CParWorker};
use crate::f2::storage::build::core::{CBuildRange, CBuildRangeOut};
use crate::f2::storage::compact::runner::par_api::CSiftParCommon;
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicI32, Ordering as AtomicOrdering};
use sift_abi::{HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::pg::externs::sift_pg_tranche_register;
use sift_pg_base::pg::{RelFields as _, guard};

static DSA_TRANCHE: AtomicI32 = AtomicI32::new(0);
static CMT_TRANCHE: AtomicI32 = AtomicI32::new(0);

fn cached_tranche(slot: &AtomicI32, name: &core::ffi::CStr) -> Result<c_int, SiftError> {
    let cur = slot.load(AtomicOrdering::Relaxed);
    if cur > 0 {
        return Ok(cur);
    }
    let tr = guard(|| unsafe { (crate::host::bindings().crt.sift_tranche_shared)(name.as_ptr()) })?;
    slot.store(tr, AtomicOrdering::Relaxed);
    Ok(tr)
}

/* ---- `build_ffi/par/mod.rs` hooks ---- */
pub fn sift_r3_par_workers_info_try(
    heap: &HostRel,
    info: &mut sift_pg_sys::pg::IndexInfo,
    req_out: &mut c_int,
    blocks_out: &mut u32,
    tuples_out: &mut f64,
) -> Result<(), sift_host::SiftError> {
    crate::guard::call_host(|err| unsafe {
        sift_bl_par_workers_info(heap.as_ptr(), core::ptr::from_ref(info).cast(), req_out, blocks_out, tuples_out, err)
    })
}
pub fn sift_r3_par_worker_number() -> c_int {
    unsafe { sift_pg_sys::pg::ParallelWorkerNumber }
}
pub fn sift_r3_par_pcxt_nworkers(pcxt: &sift_pg_sys::pg::ParallelContext) -> c_int {
    pcxt.nworkers_launched
}
pub fn sift_r3_par_pcxt_seg(pcxt: &sift_pg_sys::pg::ParallelContext) -> *mut c_void {
    pcxt.seg.cast()
}
pub fn sift_r3_par_spin_init(lock: &mut u8) {
    unsafe { sift_bl_spin_init(core::ptr::from_mut(lock)) };
}
pub fn sift_r3_par_spin_acquire(lock: &mut u8) {
    unsafe { sift_bl_spin_acquire(core::ptr::from_mut(lock)) };
}
pub fn sift_r3_par_spin_release(lock: &mut u8) {
    unsafe { sift_bl_spin_release(core::ptr::from_mut(lock)) };
}
pub fn sift_r3_par_add_worker_batches(sh_slot: &mut c_int) {
    unsafe { sift_bl_par_add_worker_batches(core::ptr::from_mut(sh_slot)) };
}
pub fn sift_r3_par_merge_worker_batches(sh_val: c_int) {
    sift_bl_par_merge_worker_batches(sh_val);
}
pub fn sift_r3_par_set_col_workers(n: c_int) {
    sift_bl_par_set_col_workers(n);
}
pub fn sift_r3_par_tuplesort_est(np: c_int) -> Result<usize, SiftError> {
    let mut size = 0;
    crate::guard::call_host(|err| unsafe { sift_bl_tuplesort_est(np, &mut size, err) })?;
    Ok(size)
}
pub fn sift_r3_par_scan_est_try(heap: &HostRel, snap: &HostSnap) -> Result<usize, SiftError> {
    let mut size = 0;
    crate::guard::call_host(|err| unsafe { sift_bl_par_scan_est(heap.as_ptr(), snap.as_ptr(), &mut size, err) })?;
    Ok(size)
}
pub fn sift_r3_par_bulk_file_private(index: &HostRel) -> bool {
    crate::f2::manifest::rt::bulk::sift_bulk_run_file_private(index)
}
pub fn sift_r3_par_common_init(common: &mut [u8; 44], heap: &HostRel, index: &HostRel, concurrent: bool) {
    const { assert!(core::mem::size_of::<CSiftParCommon>() == 44) };
    let val =
        CSiftParCommon { heaprelid: heap.oid(), indexrelid: index.oid(), isconcurrent: concurrent, _rest: [0; 35] };
    unsafe { sift_pg_base::guard::copy_opt(core::ptr::from_ref(&val).cast::<u8>(), common.as_mut_ptr(), 44) };
}
pub fn sift_r3_par_barrier_init(bar: &mut [u64; 7]) {
    unsafe { (crate::host::bindings().crt.sift_par_barrier_init)(bar.as_mut_ptr().cast()) };
}
pub fn sift_r3_par_barrier_await_try(member: &mut CParMember, np: c_int) -> Result<(), sift_host::SiftError> {
    Ok(guard(|| unsafe {
        (crate::host::bindings().crt.sift_par_barrier_await)(
            core::ptr::from_mut(member).cast(),
            np,
            sift_bl_wait_event_par_build(),
        );
    })?)
}
pub fn sift_r3_par_barrier_lead_try(member: &mut CParMember) -> Result<(), sift_host::SiftError> {
    Ok(guard(|| unsafe {
        (crate::host::bindings().crt.sift_par_barrier_lead)(
            core::ptr::from_mut(member).cast(),
            sift_bl_wait_event_par_build(),
        );
    })?)
}
pub fn sift_r3_par_barrier_arrive_try(member: &mut CParMember) -> Result<bool, SiftError> {
    Ok(guard(|| unsafe {
        (crate::host::bindings().crt.sift_par_barrier_arrive)(
            core::ptr::from_mut(member).cast(),
            sift_bl_wait_event_par_build(),
        )
    })?)
}
pub fn sift_r3_par_stage_dsa_tranche_try() -> Result<c_int, SiftError> {
    cached_tranche(&DSA_TRANCHE, c"sift_f2_build_dsa")
}
pub fn sift_r3_par_commit_tranche_try() -> Result<c_int, SiftError> {
    cached_tranche(&CMT_TRANCHE, c"sift_f2_build_commit")
}
pub fn sift_r3_par_tranche_register(id: c_int, is_dsa: bool) {
    let name = if is_dsa { c"sift_f2_build_dsa" } else { c"sift_f2_build_commit" };
    unsafe { sift_pg_tranche_register(id, name.as_ptr()) };
}
pub fn sift_r3_par_init_scan_try(heap: &HostRel, pscan: &mut c_void, snap: &HostSnap) -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_par_init_scan(heap.as_ptr(), pscan, snap.as_ptr(), err) })
}
pub fn sift_r3_par_tuplesort_init_try(
    ss: &mut c_void,
    np: c_int,
    seg: &mut sift_pg_sys::pg::dsm_segment,
) -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_par_tuplesort_init(ss, np, core::ptr::from_mut(seg).cast(), err) })
}
pub fn sift_r3_par_tuplesort_attach_try(
    ss: &mut c_void,
    seg: &mut sift_pg_sys::pg::dsm_segment,
) -> Result<(), sift_host::SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_par_tuplesort_attach(ss, core::ptr::from_mut(seg).cast(), err) })
}
pub fn sift_r3_par_beginscan_parallel_try(
    heap: &HostRel,
    pscan: &mut c_void,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    crate::guard::call_host(|err| unsafe { sift_bl_par_beginscan(heap.as_ptr(), pscan, out, err) })
}
pub fn sift_r3_par_enter_try(concurrent: bool) -> Result<*mut CParLeader, SiftError> {
    Ok(guard(|| unsafe { (crate::host::bindings().crt.sift_par_enter)(concurrent) })?.cast())
}
pub fn sift_r3_par_setup_try(
    ldr: &mut CParLeader,
    nworkers: c_int,
    shared_sz: usize,
    parts_sz: usize,
    snap: Option<&HostSnap>,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let snap = snap.map_or(core::ptr::null_mut(), |s| core::ptr::from_ref(s).cast_mut());
    *ok_out = guard(|| unsafe {
        (crate::host::bindings().crt.sift_par_setup)(
            core::ptr::from_mut(ldr).cast(),
            c"sift_f2_build_worker".as_ptr(),
            nworkers,
            shared_sz,
            parts_sz,
            snap,
        )
    })?;
    Ok(())
}
pub fn sift_r3_par_launch_try(
    ldr: &mut CParLeader,
    index: &HostRel,
    nworkers: c_int,
    phase: &mut CParMember,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    *ok_out = guard(|| unsafe {
        (crate::host::bindings().crt.sift_par_launch)(
            core::ptr::from_mut(ldr).cast(),
            c"sift_col".as_ptr(),
            index.as_ptr(),
            nworkers,
            core::ptr::from_mut(phase).cast(),
        )
    })?;
    Ok(())
}
pub fn sift_r3_par_wait_try(ldr: &mut CParLeader) -> Result<(), SiftError> {
    Ok(guard(|| unsafe { (crate::host::bindings().crt.sift_par_wait)(core::ptr::from_mut(ldr).cast()) })?)
}
use crate::storage::build::core::staging::SharedArea;
pub fn sift_r3_par_fuse_share_try(
    fz: &sift_abi::handles::SiftF2ScopeFuse,
    area: SharedArea,
    chunk: u64,
    files: &core::cell::UnsafeCell<sift_pg_sys::pg::SharedFileSet>,
    pcxt: &mut sift_pg_sys::pg::ParallelContext,
) -> Result<(), SiftError> {
    let at = area.address(chunk)?;
    Ok(guard(|| unsafe {
        (crate::host::bindings().scope.sift_f2_scope_fuse_share)(
            fz.as_ptr().cast(),
            at,
            &raw mut (*files.get()).fs,
            core::ptr::from_mut(pcxt),
        );
    })?)
}
pub fn sift_r3_par_fuse_par_leader_try(
    area: SharedArea,
    fz: &sift_abi::handles::SiftF2ScopeFuse,
    files: &core::cell::UnsafeCell<sift_pg_sys::pg::SharedFileSet>,
    splits: &[CBuildRange],
    rout: &[CBuildRangeOut],
    concurrent: bool,
) -> Result<(), sift_host::SiftError> {
    Ok(guard(|| unsafe {
        (crate::host::bindings().scope.sift_f2_scope_fuse_par_leader)(
            fz.as_ptr().cast(),
            files.get().cast(),
            area.as_ptr().cast(),
            splits.as_ptr().cast(),
            rout.as_ptr().cast(),
            splits.len().min(rout.len()) as c_int,
            concurrent,
        );
    })?)
}
pub fn sift_r3_par_fuse_par_worker_try(
    area: SharedArea,
    chunk: u64,
    files: &core::cell::UnsafeCell<sift_pg_sys::pg::SharedFileSet>,
) -> Result<(), sift_host::SiftError> {
    let at = { area.address(chunk)? };
    Ok(guard(|| unsafe {
        (crate::host::bindings().scope.sift_f2_scope_fuse_par_worker)(at, files.get().cast(), area.as_ptr().cast())
    })?)
}
pub fn sift_r3_par_fuse_par_cleanup_try(area: SharedArea, chunk: u64) -> Result<(), sift_host::SiftError> {
    let at = { area.address(chunk)? };
    Ok(guard(|| unsafe { (crate::host::bindings().scope.sift_f2_scope_fuse_par_cleanup)(at, area.as_ptr().cast()) })?)
}
pub fn sift_r3_par_worker_begin_try(w: &mut CParWorker, toc: &mut sift_pg_sys::pg::shm_toc) -> Result<(), SiftError> {
    Ok(guard(|| unsafe {
        (crate::host::bindings().crt.sift_par_worker_begin)(
            core::ptr::from_mut(w).cast(),
            core::ptr::from_mut(toc).cast(),
        )
    })?)
}
pub fn sift_r3_par_worker_enter_globals(index: &HostRel, file_private: bool, outer_b: &mut u32, outer_bulk: &mut u32) {
    let oid = index.oid();
    *outer_b = sift_bl_set_col_building(oid);
    *outer_bulk = crate::f2::manifest::rt::bulk::sift_bulk_run_set_building(if file_private { oid } else { 0 });
}
pub fn sift_r3_par_worker_leave_globals(outer_b: u32, outer_bulk: u32) {
    let _ = crate::f2::manifest::rt::bulk::sift_bulk_run_set_building(outer_bulk);
    let _ = sift_bl_set_col_building(outer_b);
}
/* ---- `build_ffi/stage_abi.rs` hooks ---- */
pub fn sift_r3_st_stats_set_cur(stats: Option<&[core::sync::atomic::AtomicU64; 15]>) {
    unsafe { sift_bl_stage_stats_set_cur(stats.map_or(core::ptr::null_mut(), |s| s.as_ptr().cast_mut().cast())) };
}
pub use crate::f2::storage::build::core::pg::build::sift_r3_bld_gate_write_try as sift_r3_st_gate_build_write_try;
