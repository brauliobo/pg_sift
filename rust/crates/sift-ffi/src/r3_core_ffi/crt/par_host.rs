//! Rust orchestration and leaf adapters replacing `src/host_pg/par_host.c`.

use super::{
    ERRCODE_PROGRAM_LIMIT_EXCEEDED, OP_MCXT_ALLOC_ALIGNED, OP_PAR_CALL_FALLBACK, OP_PAR_CALL_FEED,
    OP_PAR_CALL_FINISH, OP_PAR_CALL_MAY_FEED, OP_PAR_CALL_OVF_DRAIN, OP_PAR_CALL_RELEASE,
    OP_PAR_CALL_SEAL, OP_PAR_ERR_RETHROW, Q_PAR_ARENA_INIT, Q_PAR_AUX_WORKERS, Q_PAR_COLZ_FINI,
    Q_PAR_COLZ_INIT, Q_PAR_INT_PEND, Q_PAR_LEASE_CLEAR, Q_PAR_LEASE_GET, Q_PAR_LOG_SPAWNED,
    Q_PAR_MAX_PER_GATHER, Q_PAR_MAX_WORKERS, Q_PAR_POOL_REG_EXIT, Q_PAR_SCAN_ON,
    Q_PAR_SHOULD_CANCEL, Q_PAR_SIGMASK_POP, Q_PAR_SIGMASK_PUSH, Q_PAR_USABLE, Q_SHM_MY_PROCNO,
    crt_q, crt_q_bool, crt_q_ptr, crt_ret_bool, crt_ret_ptr, crt_void, set_pg_err,
    sift_r3_host_check_interrupts,
};
use crate::core_runtime::shm_morsel::{CMorselQueue, sift_rs_morsel_init_weighted};
use crate::core_runtime::shm_par::CShmErr;
use crate::r3_core_ffi::{pg_rs_call, st_try};
use crate::r3_csys_ffi::par_morsel::{
    CParArenas, CParCfg, CParOps, CParRange, FallbackItemFn, FeedSlotFn, FinishFn, MayFeedFn,
    OverflowDrainFn, ReleaseSlotFn, SealFn, sift_rs_par_run,
};
use crate::r3_csys_ffi::par_pool::{
    CParLease, sift_rs_par_lease_init, sift_rs_par_pool_before_shmem_exit,
    sift_rs_par_pool_fork_child, sift_rs_par_pool_proc_exit, sift_rs_par_pool_wait,
    sift_rs_test_par_pool_idle,
};
use crate::r3_f2_pc_ffi::pg_rs_call_out;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};

// =========================================================================
// 3. Par Pool / Morsel Host Adapters & Entrypoints (`par_host.c` -> Rust)
// =========================================================================

#[inline]
pub(crate) unsafe fn sift_par_host_usable() -> bool {
    unsafe { crt_q_bool(Q_PAR_USABLE, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_par_host_max_parallel_workers() -> c_int {
    unsafe { crt_q(Q_PAR_MAX_WORKERS, ptr::null(), ptr::null(), 0) as c_int }
}

#[inline]
pub(crate) unsafe fn sift_par_host_max_per_gather() -> c_int {
    unsafe { crt_q(Q_PAR_MAX_PER_GATHER, ptr::null(), ptr::null(), 0) as c_int }
}

#[inline]
pub(crate) unsafe fn sift_par_host_parallel_scan_on() -> bool {
    unsafe { crt_q_bool(Q_PAR_SCAN_ON, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_par_host_my_procno() -> c_int {
    unsafe { crt_q(Q_SHM_MY_PROCNO, ptr::null(), ptr::null(), 0) as c_int }
}

#[inline]
pub(crate) unsafe fn sift_par_host_lease_get() -> *mut CParLease {
    unsafe { crt_q_ptr(Q_PAR_LEASE_GET, ptr::null(), ptr::null(), 0).cast() }
}

#[inline]
pub(crate) unsafe fn sift_par_host_lease_clear() {
    unsafe {
        crt_q(Q_PAR_LEASE_CLEAR, ptr::null(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_par_host_register_exit() {
    unsafe {
        crt_q(Q_PAR_POOL_REG_EXIT, ptr::null(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_par_host_aux_workers(delta: c_int) {
    unsafe {
        crt_q(
            Q_PAR_AUX_WORKERS,
            ptr::null(),
            ptr::null(),
            i64::from(delta),
        );
    }
}

#[inline]
pub(crate) unsafe fn sift_par_host_colz_init() {
    unsafe {
        crt_q(Q_PAR_COLZ_INIT, ptr::null(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_par_host_colz_fini() {
    unsafe {
        crt_q(Q_PAR_COLZ_FINI, ptr::null(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_par_host_should_cancel() -> bool {
    unsafe { crt_q_bool(Q_PAR_SHOULD_CANCEL, ptr::null(), ptr::null(), 0) }
}

pub(crate) unsafe fn sift_par_host_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_r3_host_check_interrupts(err) }
}

#[inline]
pub(crate) unsafe fn sift_par_host_interrupt_pending() -> bool {
    unsafe { crt_q_bool(Q_PAR_INT_PEND, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_par_host_sigmask_push(saved_buf: *mut u8, saved_cap: usize) -> bool {
    unsafe {
        crt_q_bool(
            Q_PAR_SIGMASK_PUSH,
            saved_buf.cast(),
            ptr::null(),
            saved_cap as i64,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_par_host_sigmask_pop(saved_buf: *const u8) {
    unsafe {
        crt_q(Q_PAR_SIGMASK_POP, saved_buf.cast(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_par_host_log_spawned(spawned: c_int) {
    unsafe {
        crt_q(
            Q_PAR_LOG_SPAWNED,
            ptr::null(),
            ptr::null(),
            i64::from(spawned),
        );
    }
}

pub(crate) unsafe fn sift_par_host_alloc_morsel_queue(
    bytes: usize,
    out: *mut *mut CMorselQueue,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SIFT_PAR_SHM_ALIGN == 128
    unsafe {
        crt_ret_ptr(
            OP_MCXT_ALLOC_ALIGNED,
            &[ptr::null_mut()],
            &[bytes as u64, 128, 0],
            &[],
            out.cast(),
            err,
        )
    }
}

pub(crate) unsafe fn sift_par_host_call_feed(
    f: FeedSlotFn,
    ctx: *mut c_void,
    item: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_bool(
            OP_PAR_CALL_FEED,
            &[f as *mut c_void, ctx],
            &[u64::from(item)],
            &[],
            out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_par_host_call_release(
    f: ReleaseSlotFn,
    ctx: *mut c_void,
    item: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_PAR_CALL_RELEASE,
            &[f as *mut c_void, ctx],
            &[u64::from(item)],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_par_host_call_may_feed(
    f: MayFeedFn,
    ctx: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_bool(
            OP_PAR_CALL_MAY_FEED,
            &[f as *mut c_void, ctx],
            &[],
            &[],
            out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_par_host_call_fallback(
    f: FallbackItemFn,
    ctx: *mut c_void,
    item: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_PAR_CALL_FALLBACK,
            &[f as *mut c_void, ctx],
            &[u64::from(item)],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_par_host_call_seal(
    f: SealFn,
    ctx: *mut c_void,
    nparts: *mut u32,
    serr: *mut CShmErr,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_bool(
            OP_PAR_CALL_SEAL,
            &[f as *mut c_void, ctx, nparts.cast(), serr.cast()],
            &[],
            &[],
            out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_par_host_call_finish(
    f: FinishFn,
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_void(OP_PAR_CALL_FINISH, &[f as *mut c_void, ctx], &[], &[], err) }
}

pub(crate) unsafe fn sift_par_host_call_overflow_drain(
    f: OverflowDrainFn,
    ctx: *mut c_void,
    left: *const CParRange,
    nleft: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_PAR_CALL_OVF_DRAIN,
            &[f as *mut c_void, ctx, left.cast_mut().cast()],
            &[u64::from(nleft)],
            &[],
            err,
        )
    }
}

// ---- Par pool callbacks & direct public C-ABI exports ----

pub(crate) unsafe extern "C" fn sift_crt_par_lease_init(lease: *mut CParLease) {
    unsafe { sift_rs_par_lease_init(lease) };
}

pub(crate) extern "C" fn sift_crt_par_pool_before_shmem_exit() {
    sift_rs_par_pool_before_shmem_exit();
}

pub(crate) extern "C" fn sift_crt_par_pool_proc_exit() {
    sift_rs_par_pool_proc_exit();
}

pub(crate) extern "C" fn sift_crt_par_pool_fork_child() {
    sift_rs_par_pool_fork_child();
}

#[cfg(feature = "testing")]
pub(crate) extern "C" fn sift_crt_test_par_pool_idle() -> bool {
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
            st_try!(crt_ret_ptr(
                OP_MCXT_ALLOC_ALIGNED,
                &[cx],
                &[core::mem::size_of::<CParArenas>() as u64, 128, 4],
                &[],
                &mut ar_raw,
                eb,
            ));
            let ar = &mut *ar_raw.cast::<CParArenas>();
            ar.n = nthreads;
            for t in 0..(nthreads as usize) {
                let mut slab: *mut c_void = ptr::null_mut();
                st_try!(crt_ret_ptr(
                    OP_MCXT_ALLOC_ALIGNED,
                    &[cx],
                    &[total_slab as u64, 64, 1],
                    &[],
                    &mut slab,
                    eb,
                ));
                let sizes = [sz0, sz1, sz2];
                crt_q(
                    Q_PAR_ARENA_INIT,
                    (&raw mut ar.w[t]).cast(),
                    slab.cast(),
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
    rel: *mut c_void,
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
                crt_void(
                    OP_PAR_ERR_RETHROW,
                    &[rel, (&raw const werr).cast_mut().cast()],
                    &[],
                    &[],
                    eb,
                )
            });
        }
    }
    ok
}
