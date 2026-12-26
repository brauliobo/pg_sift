//! Rust orchestration and unified leaf adapters replacing `src/host_pg/core_worker_par.c`
//! and `src/host_pg/core_worker_par_ext.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64};

use sift_abi::{SiftErrBuf, SiftStatus};

use super::{
    OP_INIT_SUBSYS, OP_OPS_OBJ_ACCESS, OP_PAR_BARRIER_AW, OP_PAR_CV_SLEEP, OP_PAR_END,
    OP_PAR_ENTER, OP_PAR_LAUNCH_CORE, OP_PAR_LAUNCH_WRK, OP_PAR_SETUP, OP_PAR_WAIT,
    OP_PAR_WAIT_FIN, OP_PAR_WRK_BEGIN, OP_PAR_WRK_END, OP_WRK_REG_BGW, OP_WRK_STAMP_OK,
    OP_WRK_SUBJECT, OP_WRK_SUBJECT_DB, Q_HEAP_OF_REL, Q_INDEX_RETIRE_BEGIN, Q_IS_XACT_STATE,
    Q_MAINT_CTX_PUSH, Q_OPS_CAN_TRACK, Q_OPS_EMIT_LOG, Q_OPS_IN_PEND_DEL, Q_OPS_LOG_MIN,
    Q_PAR_BAR_ATTACH, Q_PAR_BAR_DETACH, Q_PAR_BAR_INIT, Q_PAR_BAR_PTRS, Q_PAR_CV_BCAST,
    Q_PAR_CV_CANCEL, Q_PAR_CV_PREP, Q_PAR_LDR_PART, Q_PAR_REG_EXIT, Q_PAR_STOP, Q_PAR_TERM,
    Q_REG_SYSCACHE_CB, Q_REL_IS_PLAIN_SLOW, Q_STMT_START_TS, Q_WRK_BGW_TYPE, Q_WRK_LEASE_MS,
    Q_WRK_MAX_GUC, Q_WRK_MAX_PROCS, Q_WRK_NAP_IO, Q_WRK_QUEUE_ENTER_IO, Q_WRK_REFUSED,
    Q_WRK_REG_HELD_EXIT, Q_WRK_SLOTS, crt_q, crt_q_bool, crt_q_ptr, crt_ret_bool, crt_ret_i32,
    crt_ret_ptr, crt_void, set_invariant,
};
use crate::r3_core_ffi::dispatch::{
    sift_rs_r3_dispatch_count, sift_rs_r3_dispatch_rel_is_plain, sift_rs_r3_dispatch_subxact,
    sift_rs_r3_dispatch_syscache, sift_rs_r3_dispatch_xact,
};
use crate::r3_core_ffi::ops_inspect::{
    sift_rs_r3_ops_subxact_files, sift_rs_r3_ops_xact_files_end,
};
use crate::r3_core_ffi::parbuild::{
    CParMember, sift_rs_r3_par_barrier_arrive, sift_rs_r3_par_barrier_await,
    sift_rs_r3_par_barrier_lead, sift_rs_r3_par_launch, sift_rs_r3_par_members_exit,
};
use crate::r3_core_ffi::worker::{
    CWorkerMainFn, sift_rs_r3_worker_get_main, sift_rs_r3_worker_ok, sift_rs_r3_worker_register,
    sift_rs_r3_worker_release_self, sift_rs_r3_worker_started,
};
use crate::r3_core_ffi::{CRelFileLocator, pg_rs_call};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

// ---- Worker host adapters ----

#[inline]
pub(crate) unsafe fn sift_r3_host_worker_slots() -> *mut AtomicU64 {
    unsafe { crt_q_ptr(Q_WRK_SLOTS, ptr::null(), ptr::null(), 0).cast() }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_worker_refused() -> *mut AtomicU64 {
    unsafe { crt_q_ptr(Q_WRK_REFUSED, ptr::null(), ptr::null(), 0).cast() }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_worker_lease_ms() -> i32 {
    unsafe { crt_q(Q_WRK_LEASE_MS, ptr::null(), ptr::null(), 0) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_worker_max_guc() -> i32 {
    unsafe { crt_q(Q_WRK_MAX_GUC, ptr::null(), ptr::null(), 0) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_worker_max_procs() -> i32 {
    unsafe { crt_q(Q_WRK_MAX_PROCS, ptr::null(), ptr::null(), 0) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_worker_bgw_type() -> *const c_char {
    unsafe { crt_q_ptr(Q_WRK_BGW_TYPE, ptr::null(), ptr::null(), 0).cast() }
}

pub(crate) unsafe fn sift_r3_host_worker_register_bgw(
    kind: i32,
    job_name: *const c_char,
    subject: *const c_char,
    main_arg: usize,
    slot: i32,
    claim: u64,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_bool(
            OP_WRK_REG_BGW,
            &[job_name.cast_mut().cast(), subject.cast_mut().cast()],
            &[main_arg as u64, claim],
            &[i64::from(kind), i64::from(slot)],
            out_ok,
            err,
        )
    }
}

#[repr(C)]
struct CLogRefusedArgs {
    job_name: *const c_char,
    subject: *const c_char,
    hint: *const c_char,
    max_w: i32,
    running: i32,
    max_p: i32,
    is_log: bool,
    for_index: bool,
}

pub(crate) unsafe fn sift_r3_host_worker_log_refused(
    is_log: bool,
    for_index: bool,
    job_name: *const c_char,
    subject: *const c_char,
    max_w: i32,
    running: i32,
    max_p: i32,
    hint: *const c_char,
) {
    let args = CLogRefusedArgs {
        job_name,
        subject,
        hint,
        max_w,
        running,
        max_p,
        is_log,
        for_index,
    };
    unsafe {
        crt_q(Q_WRK_BGW_TYPE, (&raw const args).cast(), ptr::null(), 1);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_worker_register_held_exit() {
    unsafe {
        crt_q(Q_WRK_REG_HELD_EXIT, ptr::null(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_worker_queue_enter_io() {
    unsafe {
        crt_q(Q_WRK_QUEUE_ENTER_IO, ptr::null(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_worker_nap_io(ms: i64) {
    unsafe {
        crt_q(Q_WRK_NAP_IO, ptr::null(), ptr::null(), ms);
    }
}

pub(crate) unsafe fn sift_r3_host_worker_stamp_ok(
    index: *mut c_void,
    job: i32,
    now: i64,
    ms: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_WRK_STAMP_OK,
            &[index],
            &[u64::from(ms)],
            &[i64::from(job), now],
            err,
        )
    }
}

// ---- Worker direct C-ABI exports & callbacks ----

pub(crate) unsafe extern "C" fn sift_crt_worker_get_main(kind: c_int) -> CWorkerMainFn {
    sift_rs_r3_worker_get_main(kind)
}

pub(crate) extern "C" fn sift_crt_worker_started(slot: c_int, claim: u64, kind: c_int) {
    sift_rs_r3_worker_started(slot, claim, kind);
}

pub(crate) extern "C" fn sift_crt_worker_release_self() {
    sift_rs_r3_worker_release_self();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_worker_subject(index: *mut c_void) -> *mut c_char {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            crt_ret_ptr(
                OP_WRK_SUBJECT,
                &[index],
                &[],
                &[],
                ptr::from_mut(out).cast(),
                eb,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_worker_subject_db() -> *mut c_char {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            crt_ret_ptr(
                OP_WRK_SUBJECT_DB,
                &[],
                &[],
                &[],
                ptr::from_mut(out).cast(),
                eb,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_worker_register(
    kind: c_int,
    subject: *const c_char,
    main_arg: usize,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_r3_worker_register(kind, subject, main_arg, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_worker_ok(index: *mut c_void, job: c_int, start: i64) {
    unsafe { pg_rs_call(index, |eb| sift_rs_r3_worker_ok(index, job, start, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_worker_init() {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_INIT_SUBSYS, &[], &[], &[5], eb)
        })
    };
}

// ---- Parbuild host adapters & direct C-ABI exports ----

#[inline]
pub(crate) unsafe fn sift_r3_host_par_leader_participation() -> bool {
    unsafe { crt_q_bool(Q_PAR_LDR_PART, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_par_register_exit() {
    unsafe {
        crt_q(Q_PAR_REG_EXIT, ptr::null(), ptr::null(), 0);
    }
}

pub(crate) unsafe fn sift_r3_host_par_barrier_ptrs(
    b: *mut c_void,
    out_joined: *mut *mut AtomicU32,
    out_aborted: *mut *mut AtomicU32,
) {
    let mut ptrs = [ptr::null_mut::<c_void>(); 2];
    unsafe {
        crt_q(Q_PAR_BAR_PTRS, b, ptrs.as_mut_ptr().cast(), 0);
        *out_joined = ptrs[0].cast();
        *out_aborted = ptrs[1].cast();
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_par_barrier_attach(b: *mut c_void) {
    unsafe {
        crt_q(Q_PAR_BAR_ATTACH, b, ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_par_barrier_detach(b: *mut c_void) {
    unsafe {
        crt_q(Q_PAR_BAR_DETACH, b, ptr::null(), 0);
    }
}

pub(crate) unsafe fn sift_r3_host_par_barrier_arrive_wait(
    b: *mut c_void,
    wait_event: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_void(OP_PAR_BARRIER_AW, &[b], &[u64::from(wait_event)], &[], err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_par_cv_broadcast(b: *mut c_void) {
    unsafe {
        crt_q(Q_PAR_CV_BCAST, b, ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_par_cv_prepare(b: *mut c_void) {
    unsafe {
        crt_q(Q_PAR_CV_PREP, b, ptr::null(), 0);
    }
}

pub(crate) unsafe fn sift_r3_host_par_cv_sleep(
    b: *mut c_void,
    wait_event: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_void(OP_PAR_CV_SLEEP, &[b], &[u64::from(wait_event)], &[], err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_par_cv_cancel() {
    unsafe {
        crt_q(Q_PAR_CV_CANCEL, ptr::null(), ptr::null(), 0);
    }
}

pub(crate) unsafe fn sift_r3_host_par_wait_workers_finish(
    pcxt: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_void(OP_PAR_WAIT_FIN, &[pcxt], &[], &[], err) }
}

pub(crate) unsafe fn sift_r3_host_par_launch_core(
    ldr: *mut c_void,
    what: *const c_char,
    index: *mut c_void,
    nworkers: i32,
    out_attached: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_bool(
            OP_PAR_LAUNCH_CORE,
            &[ldr, what.cast_mut().cast(), index],
            &[],
            &[i64::from(nworkers)],
            out_attached,
            err,
        )
    }
}

pub(crate) extern "C" fn sift_crt_par_members_exit() {
    sift_rs_r3_par_members_exit();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_enter(concurrent: bool) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            crt_ret_ptr(OP_PAR_ENTER, &[], &[u64::from(concurrent)], &[], out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_setup(
    ldr: *mut c_void,
    worker: *const c_char,
    nworkers: c_int,
    shared_size: usize,
    parts_size: usize,
    snapshot: *mut c_void,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            crt_ret_bool(
                OP_PAR_SETUP,
                &[ldr, worker.cast_mut().cast(), snapshot],
                &[shared_size as u64, parts_size as u64],
                &[i64::from(nworkers)],
                out,
                eb,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_launch_workers(ldr: *mut c_void) -> c_int {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0 as c_int, |out, eb| {
            crt_ret_i32(OP_PAR_LAUNCH_WRK, &[ldr], &[], &[], out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_launch(
    ldr: *mut c_void,
    what: *const c_char,
    index: *mut c_void,
    nworkers: c_int,
    phase: *mut CParMember,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            if !phase.is_null() && !(*phase).joined {
                return set_invariant(
                    eb,
                    "parallel build: leader must join the barrier before launch",
                );
            }
            sift_rs_r3_par_launch(ldr, what, index, nworkers, phase, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_wait(ldr: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_PAR_WAIT, &[ldr], &[], &[], eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_terminate(ldr: *mut c_void) {
    unsafe {
        crt_q(Q_PAR_TERM, ldr, ptr::null(), 0);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_stop(ldr: *mut c_void) {
    unsafe {
        crt_q(Q_PAR_STOP, ldr, ptr::null(), 0);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_end(ldr: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_PAR_END, &[ldr], &[], &[], eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_worker_begin(w: *mut c_void, toc: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_PAR_WRK_BEGIN, &[w, toc], &[], &[], eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_worker_end(w: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_PAR_WRK_END, &[w], &[], &[], eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_barrier_init(b: *mut c_void) {
    unsafe {
        crt_q(Q_PAR_BAR_INIT, b, ptr::null(), 0);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_barrier_await(m: *mut CParMember, np: c_int, ev: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_r3_par_barrier_await(m, np, ev, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_barrier_arrive(m: *mut CParMember, ev: u32) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_r3_par_barrier_arrive(m, ev, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_barrier_lead(m: *mut CParMember, ev: u32) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_r3_par_barrier_lead(m, ev, eb)) };
}

// ---- Dispatch & Ops host adapters & direct C-ABI exports ----

#[inline]
pub(crate) unsafe fn sift_r3_host_stmt_start_ts() -> i64 {
    unsafe { crt_q(Q_STMT_START_TS, ptr::null(), ptr::null(), 0) as i64 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_is_xact_state() -> bool {
    unsafe { crt_q_bool(Q_IS_XACT_STATE, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_register_syscache_cb(cacheid: i32) {
    unsafe {
        crt_q(
            Q_REG_SYSCACHE_CB,
            ptr::null(),
            ptr::null(),
            i64::from(cacheid),
        );
    }
}

pub(crate) unsafe fn sift_r3_host_rel_is_plain_slow(relid: u32, out_valid: *mut bool) -> bool {
    let mut valid = false;
    let plain = unsafe {
        crt_q_bool(
            Q_REL_IS_PLAIN_SLOW,
            (&raw mut valid).cast(),
            ptr::null(),
            i64::from(relid),
        )
    };
    unsafe { *out_valid = valid };
    plain
}

#[inline]
pub(crate) unsafe fn sift_r3_host_ops_log_min_duration() -> i32 {
    unsafe { crt_q(Q_OPS_LOG_MIN, ptr::null(), ptr::null(), 0) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_ops_emit_log(msg: *const c_char, hint: *const c_char) {
    unsafe {
        crt_q(Q_OPS_EMIT_LOG, msg.cast(), hint.cast(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_ops_can_track_file() -> bool {
    unsafe { crt_q_bool(Q_OPS_CAN_TRACK, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_ops_file_in_pending_deletes(loc: *const CRelFileLocator) -> bool {
    unsafe { crt_q_bool(Q_OPS_IN_PEND_DEL, loc.cast(), ptr::null(), 0) }
}

pub(crate) extern "C" fn sift_crt_dispatch_count() -> u64 {
    sift_rs_r3_dispatch_count()
}

pub(crate) extern "C" fn sift_crt_dispatch_xact(ev: c_int, is_end: bool, is_pre_end: bool) {
    sift_rs_r3_dispatch_xact(ev, is_end, is_pre_end);
}

pub(crate) extern "C" fn sift_crt_dispatch_subxact(ev: c_int, sub: u32, parent: u32) {
    sift_rs_r3_dispatch_subxact(ev, sub, parent);
}

pub(crate) extern "C" fn sift_crt_dispatch_syscache(cacheid: c_int, hashval: u32) {
    sift_rs_r3_dispatch_syscache(cacheid, hashval);
}

pub(crate) extern "C" fn sift_crt_dispatch_rel_is_plain(relid: u32) -> bool {
    sift_rs_r3_dispatch_rel_is_plain(relid)
}

pub(crate) extern "C" fn sift_crt_ops_xact_files_end(is_abort: bool) {
    sift_rs_r3_ops_xact_files_end(is_abort);
}

pub(crate) extern "C" fn sift_crt_ops_subxact_files(is_abort: bool, sub: u32, parent: u32) {
    sift_rs_r3_ops_subxact_files(is_abort, sub, parent);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dispatch_begin() {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_INIT_SUBSYS, &[], &[], &[6], eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dispatch_end() {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_INIT_SUBSYS, &[], &[], &[7], eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_index_retirement_begin() {
    unsafe {
        crt_q(Q_INDEX_RETIRE_BEGIN, ptr::null(), ptr::null(), 0);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ops_init() {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_INIT_SUBSYS, &[], &[], &[8], eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_check_maintain(relid: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let heap = crt_q(Q_HEAP_OF_REL, ptr::null(), ptr::null(), i64::from(relid)) as u32;
            let mut ok = false;
            let st = crt_ret_bool(
                OP_OPS_OBJ_ACCESS,
                &[],
                &[u64::from(relid), u64::from(heap)],
                &[99],
                &mut ok,
                eb,
            );
            if st != SiftStatus::Ok || ok {
                return st;
            }
            super::sql_misc::set_rel_priv_denied(relid, heap, true, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_context(cb: *mut c_void, indexoid: u32) {
    unsafe {
        crt_q(Q_MAINT_CTX_PUSH, cb, ptr::null(), i64::from(indexoid));
    }
}
