use crate::crt::host::leaf::q_sql;
use crate::crt::host::pg_syms;
use crate::crt::host::{
    ERRCODE_PROGRAM_LIMIT_EXCEEDED, pg, set_pg_err, sift_r3_host_check_interrupts,
};
use crate::crt::pg_rs_call;
use crate::csys::par_morsel::{
    CParArenas, CParCfg, CParOps, CParRange, FallbackItemFn, FeedSlotFn, FinishFn, MayFeedFn,
    OverflowDrainFn, ReleaseSlotFn, SealFn, sift_rs_par_run,
};
#[cfg(feature = "testing")]
use crate::csys::par_pool::sift_rs_test_par_pool_idle;
use crate::csys::par_pool::{CParLease, sift_rs_par_lease_init, sift_rs_par_pool_wait};
use crate::runtime::shm_morsel::{CMorselQueue, sift_rs_morsel_init_weighted};
use crate::runtime::shm_par::CShmErr;
use core::ffi::{c_int, c_void};
use core::mem;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::global as pg_global;
#[inline]
pub(crate) fn sift_par_host_usable() -> bool {
    unsafe {
        u64::from(
            pg_syms::IsUnderPostmaster
                && pg_syms::MyBackendType == pg_syms::B_BACKEND
                && pg_syms::ParallelWorkerNumber < 0,
        ) != 0
    }
}
#[inline]
pub(crate) fn sift_par_host_max_parallel_workers() -> c_int {
    unsafe { (i64::from(pg_syms::max_parallel_workers) as u64) as i32 }
}
#[inline]
pub(crate) fn sift_par_host_max_per_gather() -> c_int {
    unsafe { (i64::from(pg_syms::max_parallel_workers_per_gather) as u64) as i32 }
}
#[inline]
pub(crate) fn sift_par_host_parallel_scan_on() -> bool {
    unsafe { pg_syms::sift_parallel_scan }
}
#[inline]
pub(crate) fn sift_par_host_my_procno() -> c_int {
    unsafe { (i64::from(pg_syms::MyProcNumber) as u64) as i32 }
}
#[inline]
pub(crate) fn sift_par_host_lease_get() -> *mut CParLease {
    q_sql::par_lease_get().cast()
}
pub(crate) use crate::crt::host::leaf::q_sql::par_lease_clear as sift_par_host_lease_clear;
pub(crate) use crate::crt::host::leaf::q_sql::par_pool_reg_exit as sift_par_host_register_exit;
#[inline]
pub(crate) fn sift_par_host_aux_workers(delta: c_int) {
    pg_syms::sift_maint_aux_workers((i64::from(delta)) as i32);
}
pub(crate) use crate::crt::host::leaf::q_sql::par_colz_fini as sift_par_host_colz_fini;
pub(crate) use crate::crt::host::leaf::q_sql::par_colz_init as sift_par_host_colz_init;
#[inline]
pub(crate) fn sift_par_host_should_cancel() -> bool {
    q_sql::par_should_cancel() != 0
}
pub(crate) unsafe fn sift_par_host_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_r3_host_check_interrupts(err) }
}
#[inline]
pub(crate) fn sift_par_host_interrupt_pending() -> bool {
    unsafe { u64::from(pg_syms::InterruptPending != 0) != 0 }
}
#[inline]
pub(crate) unsafe fn sift_par_host_sigmask_push(saved_buf: *mut u8, saved_cap: usize) -> bool {
    unsafe { q_sql::par_sigmask_push(saved_buf.cast(), saved_cap as i64) != 0 }
}
#[inline]
pub(crate) unsafe fn sift_par_host_sigmask_pop(saved_buf: *const u8) {
    unsafe { q_sql::par_sigmask_pop(saved_buf.cast()) };
}
pub(crate) unsafe fn sift_par_host_alloc_morsel_queue(
    bytes: usize,
    out: &mut *mut CMorselQueue,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out, |result| {
            pg::sift_crt_pg_alloc_aligned(ptr::null_mut(), bytes as u64, 128, 0, result, err)
        })
    }
}
pub(crate) unsafe fn sift_par_host_call_feed(
    f: FeedSlotFn,
    ctx: *mut u8,
    item: u32,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out, |result| {
            pg::sift_crt_pg_par_take(
                (f as *mut u8).cast(),
                ctx.cast(),
                u64::from(item),
                result,
                err,
            )
        })
    }
}
pub(crate) unsafe fn sift_par_host_call_release(
    f: ReleaseSlotFn,
    ctx: *mut u8,
    item: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_par_give((f as *mut u8).cast(), ctx.cast(), u64::from(item), err) }
}
pub(crate) unsafe fn sift_par_host_call_may_feed(
    f: MayFeedFn,
    ctx: *mut u8,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out, |result| {
            pg::sift_crt_pg_par_done((f as *mut u8).cast(), ctx.cast(), result, err)
        })
    }
}
pub(crate) unsafe fn sift_par_host_call_fallback(
    f: FallbackItemFn,
    ctx: *mut u8,
    item: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_par_give((f as *mut u8).cast(), ctx.cast(), u64::from(item), err) }
}
pub(crate) unsafe fn sift_par_host_call_seal(
    f: SealFn,
    ctx: *mut u8,
    nparts: *mut u32,
    serr: *mut CShmErr,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out, |result| {
            pg::sift_crt_pg_par_next(
                (f as *mut u8).cast(),
                ctx.cast(),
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
    ctx: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_par_finish((f as *mut u8).cast(), ctx.cast(), err) }
}
pub(crate) unsafe fn sift_par_host_call_overflow_drain(
    f: OverflowDrainFn,
    ctx: *mut u8,
    left: *const CParRange,
    nleft: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg::sift_crt_pg_par_ranges(
            (f as *mut u8).cast(),
            ctx.cast(),
            left.cast_mut().cast(),
            u64::from(nleft),
            err,
        )
    }
}
pub(crate) unsafe fn sift_crt_par_lease_init(lease: *mut CParLease) {
    unsafe { sift_rs_par_lease_init(lease) };
}
#[cfg(feature = "testing")]
pub(crate) fn sift_crt_test_par_pool_idle() -> bool {
    sift_rs_test_par_pool_idle()
}
pub unsafe extern "C" fn sift_morsel_init_weighted(
    q: *mut CMorselQueue,
    n_parts: u32,
    granules: *const u32,
    work: *const u64,
    n_participants: u32,
) {
    unsafe {
        if !sift_rs_morsel_init_weighted(q, n_parts, granules, work, n_participants) {
            let det = format!("A parallel scan holds at most {} granules.", u32::MAX);
            pg_global::call(|eb| {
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
pub unsafe extern "C" fn sift_par_arenas_create(
    cx: *mut c_void,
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
        pg_global::call_out(ptr::null_mut(), |out, eb| {
            let mut ar_raw: *mut u8 = ptr::null_mut();
            st_try!(crate::crt::host::return_value(&mut ar_raw, |result| {
                pg::sift_crt_pg_alloc_aligned(
                    cx.cast(),
                    mem::size_of::<CParArenas>() as u64,
                    128,
                    4,
                    result,
                    eb,
                )
            }));
            let ar = &mut *ar_raw.cast::<CParArenas>();
            ar.n = nthreads;
            for t in 0..(nthreads as usize) {
                let mut slab: *mut u8 = ptr::null_mut();
                st_try!(crate::crt::host::return_value(&mut slab, |result| {
                    pg::sift_crt_pg_alloc_aligned(cx.cast(), total_slab as u64, 64, 1, result, eb)
                }));
                let sizes = [sz0, sz1, sz2];
                q_sql::par_arena_init(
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
    unsafe { pg_global::call(|eb| sift_rs_par_pool_wait(eb)) };
}
pub unsafe extern "C" fn sift_par_run(
    cfg: *const CParCfg,
    ops: *const CParOps,
    ctx: *mut c_void,
    arenas: *mut CParArenas,
    rel: *mut HostRel,
) -> bool {
    let (mut ok, mut rethrow_worker) = (true, false);
    let mut werr = CShmErr {
        code: 0,
        arg0: 0,
        arg1: 0,
        msg: [0; 96],
        hint: ptr::null(),
    };
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_par_run(crate::csys::par_morsel::SiftRsParRunArgs {
                cfg,
                ops,
                ctx,
                arenas,
                out_ok: &mut ok,
                out_rethrow_worker: &mut rethrow_worker,
                out_worker_err: &mut werr,
                err: eb,
            })
        });
        if rethrow_worker {
            pg_rs_call(rel, |eb| {
                pg::sift_crt_pg_par_rethrow(rel.cast(), (&raw const werr).cast_mut().cast(), eb)
            });
        }
    }
    ok
}
