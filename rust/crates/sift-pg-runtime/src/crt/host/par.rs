use crate::crt::host::leaf::q_sql;
use crate::crt::host::pg_syms;
use crate::crt::host::{ERRCODE_PROGRAM_LIMIT_EXCEEDED, pg, pg_err, sift_r3_host_check_interrupts};
use crate::csys::par_morsel::{CParArenas, CParCfg, CParOps, ParEnd, sift_rs_par_run};
#[cfg(feature = "testing")]
use crate::csys::par_pool::sift_rs_test_par_pool_idle;
use crate::csys::par_pool::{self, CParLease};
use crate::runtime::shm_morsel::morsel_queue_sized;
use core::ffi::{c_int, c_void};
use core::mem;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::{global as pg_global, pg_result_out};
use sift_shm::morsel::MorselHead;
#[inline]
pub(crate) fn sift_par_host_usable() -> bool {
    unsafe {
        pg_syms::IsUnderPostmaster
            && sift_pg_sys::pg::MyBackendType == sift_pg_sys::pg::BackendType::B_BACKEND
            && pg_syms::ParallelWorkerNumber < 0
    }
}
#[inline]
pub(crate) fn sift_par_host_max_parallel_workers() -> c_int {
    unsafe { sift_pg_sys::pg::max_parallel_workers }
}
#[inline]
pub(crate) fn sift_par_host_max_per_gather() -> c_int {
    unsafe { sift_pg_sys::pg::max_parallel_workers_per_gather }
}
#[inline]
pub(crate) fn sift_par_host_parallel_scan_on() -> bool {
    unsafe { pg_syms::sift_parallel_scan }
}
#[inline]
pub(crate) fn sift_par_host_my_procno() -> c_int {
    unsafe { sift_pg_sys::pg::MyProcNumber }
}
#[inline]
pub(crate) fn sift_par_host_lease_get() -> *mut CParLease {
    q_sql::par_lease_get().cast()
}
pub(crate) use crate::crt::host::leaf::q_sql::par_lease_clear as sift_par_host_lease_clear;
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
pub(crate) unsafe fn sift_par_host_check_interrupts(err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_r3_host_check_interrupts(err) }
}
#[inline]
pub(crate) unsafe fn sift_par_host_sigmask_push(saved_buf: *mut u8, saved_cap: usize) -> bool {
    unsafe { q_sql::par_sigmask_push(saved_buf.cast(), saved_cap as i64) != 0 }
}
#[inline]
pub(crate) unsafe fn sift_par_host_sigmask_pop(saved_buf: *const u8) {
    unsafe { q_sql::par_sigmask_pop(saved_buf.cast()) };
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
        if !morsel_queue_sized(q, n_parts).init(granules, work, n_participants) {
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
            let ar_raw = pg::sift_crt_pg_alloc_aligned(cx.cast(), mem::size_of::<CParArenas>() as u64, 128, 4)?;
            let ar = &mut *ar_raw.cast::<CParArenas>();
            ar.n = nthreads;
            for t in 0..(nthreads as usize) {
                let slab = pg::sift_crt_pg_alloc_aligned(cx.cast(), total_slab as u64, 64, 1)?;
                let sizes = [sz0, sz1, sz2];
                q_sql::par_arena_init((&raw mut ar.w[t]).cast(), slab, &sizes);
            }
            *out = ar_raw.cast();
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_pool_wait() {
    unsafe { pg_global::result(par_pool::wait) };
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
