//! Rust orchestration and leaf adapters replacing `src/host_pg/par_host.c`.

use crate::crt::host::ERRCODE_PROGRAM_LIMIT_EXCEEDED;
use crate::crt::host::pg;
use crate::crt::host::set_pg_err;
use crate::crt::host::sift_r3_host_check_interrupts;
use crate::crt::pg_rs_call;
use crate::csys::par_morsel::{
    CParArenas, CParCfg, CParOps, CParRange, FallbackItemFn, FeedSlotFn, FinishFn, MayFeedFn,
    OverflowDrainFn, ReleaseSlotFn, SealFn, sift_rs_par_run,
};
use crate::csys::par_pool::{
    CParLease, sift_rs_par_lease_init, sift_rs_par_pool_before_shmem_exit,
    sift_rs_par_pool_fork_child, sift_rs_par_pool_proc_exit, sift_rs_par_pool_wait,
    sift_rs_test_par_pool_idle,
};
use crate::runtime::shm_morsel::{CMorselQueue, sift_rs_morsel_init_weighted};
use crate::runtime::shm_par::CShmErr;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::common::pg_rs_call_out;

// =========================================================================
// 3. Par Pool / Morsel Host Adapters & Entrypoints (`par_host.c` -> Rust)
// =========================================================================

#[inline]
pub(crate) fn sift_par_host_usable() -> bool {
    unsafe {
        u64::from(
            crate::crt::host::pg_syms::IsUnderPostmaster
                && crate::crt::host::pg_syms::MyBackendType == crate::crt::host::pg_syms::B_BACKEND
                && crate::crt::host::pg_syms::ParallelWorkerNumber < 0,
        ) != 0
    }
}

#[inline]
pub(crate) fn sift_par_host_max_parallel_workers() -> c_int {
    unsafe { (i64::from(crate::crt::host::pg_syms::max_parallel_workers) as u64) as c_int }
}

#[inline]
pub(crate) fn sift_par_host_max_per_gather() -> c_int {
    unsafe {
        (i64::from(crate::crt::host::pg_syms::max_parallel_workers_per_gather) as u64) as c_int
    }
}

#[inline]
pub(crate) fn sift_par_host_parallel_scan_on() -> bool {
    unsafe { crate::crt::host::pg_syms::sift_parallel_scan }
}

#[inline]
pub(crate) fn sift_par_host_my_procno() -> c_int {
    unsafe { (i64::from(crate::crt::host::pg_syms::MyProcNumber) as u64) as c_int }
}

#[inline]
pub(crate) fn sift_par_host_lease_get() -> *mut CParLease {
    (crate::crt::host::leaf::q_sql::par_lease_get() as usize as *mut c_void).cast()
}

#[inline]
pub(crate) fn sift_par_host_lease_clear() {
    crate::crt::host::leaf::q_sql::par_lease_clear();
}

#[inline]
pub(crate) fn sift_par_host_register_exit() {
    crate::crt::host::leaf::q_sql::par_pool_reg_exit();
}

#[inline]
pub(crate) fn sift_par_host_aux_workers(delta: c_int) {
    crate::crt::host::pg_syms::sift_maint_aux_workers((i64::from(delta)) as c_int);
}

#[inline]
pub(crate) fn sift_par_host_colz_init() {
    crate::crt::host::leaf::q_sql::par_colz_init();
}

#[inline]
pub(crate) fn sift_par_host_colz_fini() {
    crate::crt::host::leaf::q_sql::par_colz_fini();
}

#[inline]
pub(crate) fn sift_par_host_should_cancel() -> bool {
    crate::crt::host::leaf::q_sql::par_should_cancel() != 0
}

pub(crate) unsafe fn sift_par_host_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_r3_host_check_interrupts(err) }
}

#[inline]
pub(crate) fn sift_par_host_interrupt_pending() -> bool {
    unsafe { u64::from(crate::crt::host::pg_syms::InterruptPending != 0) != 0 }
}

#[inline]
pub(crate) unsafe fn sift_par_host_sigmask_push(saved_buf: *mut u8, saved_cap: usize) -> bool {
    unsafe {
        crate::crt::host::leaf::q_sql::par_sigmask_push(saved_buf.cast(), saved_cap as i64) != 0
    }
}

#[inline]
pub(crate) unsafe fn sift_par_host_sigmask_pop(saved_buf: *const u8) {
    unsafe { crate::crt::host::leaf::q_sql::par_sigmask_pop(saved_buf.cast()) };
}

pub(crate) unsafe fn sift_par_host_alloc_morsel_queue(
    bytes: usize,
    out: *mut *mut CMorselQueue,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SIFT_PAR_SHM_ALIGN == 128
    unsafe {
        crate::crt::host::return_value(out, |result| {
            pg::sift_crt_pg_alloc_aligned(ptr::null_mut(), bytes as u64, 128, 0, result, err)
        })
    }
}

pub(crate) unsafe fn sift_par_host_call_feed(
    f: FeedSlotFn,
    ctx: *mut c_void,
    item: u32,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out, |result| {
            pg::sift_crt_pg_par_take(f as *mut c_void, ctx, u64::from(item), result, err)
        })
    }
}

pub(crate) unsafe fn sift_par_host_call_release(
    f: ReleaseSlotFn,
    ctx: *mut c_void,
    item: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_par_give(f as *mut c_void, ctx, u64::from(item), err) }
}

pub(crate) unsafe fn sift_par_host_call_may_feed(
    f: MayFeedFn,
    ctx: *mut c_void,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out, |result| {
            pg::sift_crt_pg_par_done(f as *mut c_void, ctx, result, err)
        })
    }
}

pub(crate) unsafe fn sift_par_host_call_fallback(
    f: FallbackItemFn,
    ctx: *mut c_void,
    item: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_par_give(f as *mut c_void, ctx, u64::from(item), err) }
}

pub(crate) unsafe fn sift_par_host_call_seal(
    f: SealFn,
    ctx: *mut c_void,
    nparts: *mut u32,
    serr: *mut CShmErr,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out, |result| {
            pg::sift_crt_pg_par_next(
                f as *mut c_void,
                ctx,
                nparts.cast(),
                serr.cast(),
                result,
                err,
            )
        })
    }
}

pub(crate) unsafe fn sift_par_host_call_finish(
    f: FinishFn,
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_par_finish(f as *mut c_void, ctx, err) }
}

pub(crate) unsafe fn sift_par_host_call_overflow_drain(
    f: OverflowDrainFn,
    ctx: *mut c_void,
    left: *const CParRange,
    nleft: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg::sift_crt_pg_par_ranges(
            f as *mut c_void,
            ctx,
            left.cast_mut().cast(),
            u64::from(nleft),
            err,
        )
    }
}

// ---- Par pool callbacks & direct public C-ABI exports ----

pub(crate) unsafe fn sift_crt_par_lease_init(lease: *mut CParLease) {
    unsafe { sift_rs_par_lease_init(lease) };
}

pub(crate) fn sift_crt_par_pool_before_shmem_exit() {
    sift_rs_par_pool_before_shmem_exit();
}

pub(crate) fn sift_crt_par_pool_proc_exit() {
    sift_rs_par_pool_proc_exit();
}

pub(crate) fn sift_crt_par_pool_fork_child() {
    sift_rs_par_pool_fork_child();
}

#[cfg(feature = "testing")]
pub(crate) fn sift_crt_test_par_pool_idle() -> bool {
    sift_rs_test_par_pool_idle()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_morsel_init_weighted(
    q: *mut CMorselQueue,
    n_parts: u32,
    granules: *const u32,
    work: *const u64,
    n_participants: u32,
) {
    if !unsafe { sift_rs_morsel_init_weighted(q, n_parts, granules, work, n_participants) } {
        let det = format!("A parallel scan holds at most {} granules.", u32::MAX);
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                set_pg_err(
                    eb,
                    ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                    "too many granules in one parallel scan",
                    Some(&det),
                    Some("Scan fewer parts at once."),
                )
            });
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_morsel_init(
    q: *mut CMorselQueue,
    n_parts: u32,
    granules: *const u32,
    n_participants: u32,
) {
    unsafe { sift_morsel_init_weighted(q, n_parts, granules, ptr::null(), n_participants) };
}

#[inline]
fn align_up(v: usize, align: usize) -> usize {
    (v + (align - 1)) & !(align - 1)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_arenas_create(
    cx: *mut c_void,
    nthreads: u32,
    scratch_bytes: usize,
    state_bytes: usize,
    work_bytes: usize,
) -> *mut CParArenas {
    // SIFT_ARENA_ALIGN == 64, PG_CACHE_LINE_SIZE == 128, MCXT_ALLOC_HUGE == 1, MCXT_ALLOC_ZERO == 4
    let sz0 = align_up(scratch_bytes, 64);
    let sz1 = align_up(state_bytes, 64);
    let sz2 = align_up(work_bytes, 64);
    let total_slab = sz0 + sz1 + sz2;
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            let mut ar_raw: *mut c_void = ptr::null_mut();
            st_try!(crate::crt::host::return_value(&mut ar_raw, |result| {
                pg::sift_crt_pg_alloc_aligned(
                    cx,
                    core::mem::size_of::<CParArenas>() as u64,
                    128,
                    4,
                    result,
                    eb,
                )
            }));
            let ar = &mut *ar_raw.cast::<CParArenas>();
            ar.n = nthreads;
            for t in 0..(nthreads as usize) {
                let mut slab: *mut c_void = ptr::null_mut();
                st_try!(crate::crt::host::return_value(&mut slab, |result| {
                    pg::sift_crt_pg_alloc_aligned(cx, total_slab as u64, 64, 1, result, eb)
                }));
                let sizes = [sz0, sz1, sz2];
                crate::crt::host::leaf::q_sql::par_arena_init(
                    (&raw mut ar.w[t]).cast(),
                    slab,
                    sizes.as_ptr() as usize as i64,
                );
            }
            *out = ar_raw.cast();
            SiftStatus::Ok
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_pool_wait() {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_par_pool_wait(eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_run(
    cfg: *const CParCfg,
    ops: *const CParOps,
    ctx: *mut c_void,
    arenas: *mut CParArenas,
    rel: *mut HostRel,
) -> bool {
    let mut ok = true;
    let mut rethrow_worker = false;
    let mut werr = CShmErr {
        code: 0,
        arg0: 0,
        arg1: 0,
        msg: [0; 96],
        hint: ptr::null(),
    };
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_par_run(
                cfg,
                ops,
                ctx,
                arenas,
                &mut ok,
                &mut rethrow_worker,
                &mut werr,
                eb,
            )
        });
        if rethrow_worker {
            pg_rs_call(rel, |eb| {
                pg::sift_crt_pg_par_rethrow(rel.cast(), (&raw const werr).cast_mut().cast(), eb)
            });
        }
    }
    ok
}
