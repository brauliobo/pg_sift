use crate::abi::consts::{SIG_BLOCK, SIG_SETMASK};
use crate::crt::host::leaf::q_sql;
use crate::crt::host::pg_syms;
use crate::crt::host::{ERRCODE_PROGRAM_LIMIT_EXCEEDED, pg, pg_err, sift_r3_host_check_interrupts};
use crate::csys::par_morsel::{CParArenas, CParCfg, CParOps, ParEnd, sift_rs_par_run};
#[cfg(feature = "testing")]
use crate::csys::par_pool::sift_rs_test_par_pool_idle;
use crate::csys::par_pool::{self, CParLease};
use crate::runtime::shm_morsel::morsel_queue_from_raw;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::{global as pg_global, pg_result_out};
use sift_pg_col::host::types::CArena;
use sift_shm::morsel::MorselHead;
sift_pg_base::pg_backend_local! {
    static PAR_LEASE: Cell<*mut CParLease> = const { Cell::new(ptr::null_mut()) };
    static PAR_LEASE_TRIED: Cell<bool> = const { Cell::new(false) };
}
/// The new table is zeroed, and that is how the counters start.
extern "C" fn par_lease_init(_table: *mut c_void, _arg: *mut c_void) {}
#[inline]
pub(crate) fn sift_par_host_usable() -> bool {
    unsafe {
        pg_syms::IsUnderPostmaster
            && sift_pg_sys::pg::MyBackendType == sift_pg_sys::pg::BackendType::B_BACKEND
            && pg_syms::ParallelWorkerNumber < 0
    }
}
super::host_fns! { safe
    pub(crate) fn sift_par_host_max_parallel_workers() -> c_int => sift_pg_sys::pg::max_parallel_workers;
    pub(crate) fn sift_par_host_max_per_gather() -> c_int => sift_pg_sys::pg::max_parallel_workers_per_gather;
    pub(crate) fn sift_par_host_parallel_scan_on() -> bool => pg_syms::sift_parallel_scan;
    pub(crate) fn sift_par_host_my_procno() -> c_int => sift_pg_sys::pg::MyProcNumber;
}
/// The helper threads that the backends of the server lease from each other, or null when there is no room.
pub(crate) fn sift_par_host_lease_get() -> *mut CParLease {
    if !PAR_LEASE_TRIED.replace(true) {
        let bytes = mem::size_of::<CParLease>() + 128;
        // SAFETY: the segment holds the lease behind its alignment, and stays mapped while the backend lives.
        let raw = unsafe { pg_syms::sift_dsm_try(c"sift_par_helpers_2".as_ptr(), bytes, par_lease_init) };
        if !raw.is_null() {
            let raw = raw.cast::<u8>();
            PAR_LEASE.set(raw.wrapping_add(raw.align_offset(128)).cast());
        }
    }
    PAR_LEASE.get()
}
/// Forgets the lease in a forked child.
pub(crate) fn sift_par_host_lease_clear() {
    PAR_LEASE.set(ptr::null_mut());
    PAR_LEASE_TRIED.set(false);
}
pub(crate) use crate::crt::host::leaf::q_sql::par_pool_reg_exit as sift_par_host_register_exit;
#[inline]
pub(crate) fn sift_par_host_aux_workers(delta: c_int) {
    pg_syms::sift_maint_aux_workers(delta);
}
pub(crate) use crate::crt::host::leaf::q_sql::par_colz_fini as sift_par_host_colz_fini;
pub(crate) use crate::crt::host::leaf::q_sql::par_colz_init as sift_par_host_colz_init;
#[inline]
pub(crate) fn sift_par_host_should_cancel() -> bool {
    q_sql::par_should_cancel() != 0
}
pub(crate) fn sift_par_host_check_interrupts(err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_r3_host_check_interrupts(err) }
}
/// Blocks every signal but the faults for the threads to be started, and keeps the mask of before in `saved`.
pub(crate) fn sift_par_host_sigmask_push(saved: &mut [u8; 256]) -> bool {
    let mut full = [0u8; 128];
    // SAFETY: a signal set fits in either buffer.
    unsafe {
        if pg_syms::sigfillset(full.as_mut_ptr().cast()) != 0 {
            return false;
        }
        let faults: [c_int; 7] =
            if cfg!(target_os = "macos") { [4, 5, 6, 8, 10, 11, 12] } else { [4, 5, 6, 7, 8, 11, 31] };
        for signal in faults {
            let _ = pg_syms::sigdelset(full.as_mut_ptr().cast(), signal);
        }
        pg_syms::pthread_sigmask(SIG_BLOCK, full.as_ptr().cast(), saved.as_mut_ptr().cast()) == 0
    }
}
pub(crate) fn sift_par_host_sigmask_pop(saved: &[u8; 256]) {
    // SAFETY: `saved` holds the mask that the push kept.
    let _ = unsafe { pg_syms::pthread_sigmask(SIG_SETMASK, saved.as_ptr().cast(), ptr::null_mut()) };
}
#[cfg(feature = "testing")]
pub(crate) fn sift_crt_test_par_pool_idle() -> bool {
    sift_rs_test_par_pool_idle()
}
pub unsafe extern "C" fn sift_morsel_init_weighted(
    q: *mut MorselHead,
    n_parts: u32,
    granules: *const u32,
    work: *const u64,
    n_participants: u32,
) {
    unsafe {
        let n = n_parts as usize;
        let granules = sift_pg_base::guard::opt_slice(granules, n);
        let work = (!work.is_null()).then(|| sift_pg_base::guard::opt_slice(work, n));
        if !morsel_queue_from_raw(q, Some(n_parts)).init(granules, work, n_participants) {
            let det = format!("A parallel scan holds at most {} granules.", u32::MAX);
            pg_global::result(|| {
                Err(pg_err(
                    ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                    "too many granules in one parallel scan",
                    Some(&det),
                    Some("Scan fewer parts at once."),
                ))
            });
        }
    }
}
pub unsafe extern "C" fn sift_morsel_init(q: *mut MorselHead, n_parts: u32, granules: *const u32, n_participants: u32) {
    unsafe { sift_morsel_init_weighted(q, n_parts, granules, ptr::null(), n_participants) };
}
#[inline]
fn align_up(v: usize, align: usize) -> usize {
    (v + (align - 1)) & !(align - 1)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_arenas_create(
    cx: *mut HostMemCtx,
    nthreads: u32,
    scratch_bytes: usize,
    state_bytes: usize,
    work_bytes: usize,
) -> *mut CParArenas {
    let sz0 = align_up(scratch_bytes, 64);
    let sz1 = align_up(state_bytes, 64);
    let sz2 = align_up(work_bytes, 64);
    let total_slab = sz0 + sz1 + sz2;
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let ar_raw = pg::sift_crt_pg_alloc_aligned(cx.as_ref(), mem::size_of::<CParArenas>() as u64, 128, 4)?;
            let ar = &mut *ar_raw.cast::<CParArenas>();
            ar.n = nthreads;
            for worker in ar.w.iter_mut().take(nthreads as usize) {
                let arenas: &mut [CArena; 3] = &mut *ptr::from_mut(worker).cast();
                let slab = pg::sift_crt_pg_alloc_aligned(cx.as_ref(), total_slab as u64, 64, 1)?.cast::<u8>();
                let mut rest = sift_pg_base::guard::opt_slice_mut(slab, total_slab);
                for (arena, cap) in arenas.iter_mut().zip([sz0, sz1, sz2]) {
                    let (chunk, next) = rest.split_at_mut(cap);
                    *arena = CArena { base: chunk.as_mut_ptr(), cap, used: 0, high_water: 0 };
                    rest = next;
                }
            }
            *out = ar_raw.cast();
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_par_pool_wait() {
    pg_global::result(par_pool::wait);
}
pub unsafe extern "C" fn sift_par_run(
    cfg: *const CParCfg,
    ops: *const CParOps,
    ctx: *mut c_void,
    arenas: *mut CParArenas,
    rel: *mut HostRel,
) -> bool {
    // SAFETY: C passes a job, its argument and its arenas together, and `rel` is null or open.
    unsafe {
        pg_result_out(rel, true, |is_whole| {
            match sift_rs_par_run(&*cfg, &*ops, ctx, arenas)? {
                ParEnd::Whole => {}
                ParEnd::Drained => *is_whole = false,
                ParEnd::Refused(err) => pg::sift_crt_pg_par_rethrow(rel.cast(), crate::ffi_ptr(&raw const err))?,
            }
            Ok(())
        })
    }
}
