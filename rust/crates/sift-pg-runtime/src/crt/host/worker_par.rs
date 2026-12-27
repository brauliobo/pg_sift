//! Rust orchestration and unified leaf adapters replacing `src/host_pg/core_worker_par.c`
//! and `src/host_pg/core_worker_par_ext.c`.

use super::pg;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64};

use sift_abi::{HostParallelLeader, HostRel, SiftErrBuf, SiftStatus};

use super::set_invariant;
use crate::crt::dispatch::{
    sift_rs_r3_dispatch_count, sift_rs_r3_dispatch_rel_is_plain, sift_rs_r3_dispatch_subxact,
    sift_rs_r3_dispatch_syscache, sift_rs_r3_dispatch_xact,
};
use crate::crt::ops_inspect::{sift_rs_r3_ops_subxact_files, sift_rs_r3_ops_xact_files_end};
use crate::crt::parbuild::{
    CParMember, sift_rs_r3_par_barrier_arrive, sift_rs_r3_par_barrier_await,
    sift_rs_r3_par_barrier_lead, sift_rs_r3_par_launch, sift_rs_r3_par_members_exit,
};
use crate::crt::worker::{
    CWorkerMainFn, sift_rs_r3_worker_get_main, sift_rs_r3_worker_register,
    sift_rs_r3_worker_release_self, sift_rs_r3_worker_started,
};
use crate::crt::{CRelFileLocator, pg_rs_call};
use sift_pg_f2_storage::storage::common::pg_rs_call_out;

// ---- Worker host adapters ----

#[inline]
pub(crate) fn sift_r3_host_worker_slots() -> *mut AtomicU64 {
    (crate::crt::host::leaf::q_rt::wrk_slots() as usize as *mut c_void).cast()
}

#[inline]
pub(crate) fn sift_r3_host_worker_refused() -> *mut AtomicU64 {
    (crate::crt::host::leaf::q_rt::wrk_refused() as usize as *mut c_void).cast()
}

#[inline]
pub(crate) fn sift_r3_host_worker_lease_ms() -> i32 {
    crate::crt::host::leaf::q_rt::wrk_lease_ms() as i32
}

#[inline]
pub(crate) fn sift_r3_host_worker_max_guc() -> i32 {
    unsafe { super::pg_syms::sift_max_maint_workers_val }
}

#[inline]
pub(crate) fn sift_r3_host_worker_max_procs() -> i32 {
    unsafe { super::pg_syms::max_worker_processes }
}

#[inline]
pub(crate) fn sift_r3_host_worker_bgw_type() -> *const c_char {
    unsafe { pg::sift_crt_pg_worker_type() }
}

pub(crate) unsafe fn sift_r3_host_worker_register_bgw(
    kind: i32,
    job_name: *const c_char,
    subject: *const c_char,
    main_arg: usize,
    slot: i32,
    claim: u64,
    out_ok: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_ok, |result| {
            crate::crt::host::leaf::op_par::wrk_reg_bgw(
                job_name.cast_mut().cast(),
                subject.cast_mut().cast(),
                main_arg as u64,
                claim,
                i64::from(kind),
                i64::from(slot),
                result,
                err,
            )
        })
    }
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
    if is_log {
        unsafe {
            let name = super::super::cstr_or_empty(job_name);
            let subject = super::super::cstr_or_empty(subject);
            let target = if for_index {
                format!("index \"{subject}\"")
            } else {
                subject.to_owned()
            };
            let msg = format!("sift: no background worker for {name} of {target}\0");
            let detail = format!(
                "sift.max_maint_workers is {max_w} and {running} are running; max_worker_processes is {max_p}.\0"
            );
            pg::sift_crt_pg_log(msg.as_ptr().cast(), detail.as_ptr().cast(), hint.cast());
        }
    }
}

#[inline]
pub(crate) fn sift_r3_host_worker_register_held_exit() {
    crate::crt::host::leaf::q_rt::wrk_reg_held_exit();
}

#[inline]
pub(crate) fn sift_r3_host_worker_queue_enter_io() {
    crate::crt::host::leaf::q_rt::wrk_queue_enter_io();
}

#[inline]
pub(crate) fn sift_r3_host_worker_nap_io(ms: i64) {
    if ms <= 0 {
        return;
    }
    // SAFETY: waits on `MyLatch` with `SiftMaintenanceNap` and handles interrupts via `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::crt::small::sift_rs_r3_wait(0, ms, eb)
        });
    }
}

// ---- Worker direct C-ABI exports & callbacks ----

pub(crate) fn sift_crt_worker_get_main(kind: c_int) -> CWorkerMainFn {
    sift_rs_r3_worker_get_main(kind)
}

pub(crate) fn sift_crt_worker_started(slot: c_int, claim: u64, kind: c_int) {
    sift_rs_r3_worker_started(slot, claim, kind);
}

pub(crate) fn sift_crt_worker_release_self() {
    sift_rs_r3_worker_release_self();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_worker_subject(index: *mut HostRel) -> *mut c_char {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            super::return_value(out, |result| {
                crate::crt::host::leaf::op_par::wrk_subject(index.cast(), result, eb)
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_worker_subject_db() -> *mut c_char {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            super::return_value(out, |result| {
                crate::crt::host::leaf::op_par::wrk_subject_db(result, eb)
            })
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
pub unsafe extern "C" fn sift_worker_ok(index: *mut HostRel, job: c_int, start: i64) {
    unsafe {
        pg_rs_call(index, |err| {
            pg::sift_crt_pg_worker_ok(index, job, start, err)
        })
    };
}

pub unsafe fn sift_worker_init() {
    crate::crt::host::leaf::op_par::init_workers();
}

// ---- Parbuild host adapters & direct C-ABI exports ----

#[inline]
pub(crate) fn sift_r3_host_par_leader_participation() -> bool {
    unsafe { super::pg_syms::parallel_leader_participation }
}

#[inline]
pub(crate) fn sift_r3_host_par_register_exit() {
    crate::crt::host::leaf::q_rt::par_reg_exit();
}

pub(crate) unsafe fn sift_r3_host_par_barrier_ptrs(
    b: *mut c_void,
    out_joined: &mut *mut AtomicU32,
    out_aborted: &mut *mut AtomicU32,
) {
    let mut ptrs = [ptr::null_mut::<c_void>(); 2];
    unsafe {
        pg::sift_crt_pg_barrier(b, ptrs.as_mut_ptr().cast());
        *out_joined = ptrs[0].cast();
        *out_aborted = ptrs[1].cast();
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_par_barrier_attach(b: *mut c_void) {
    unsafe { crate::crt::host::leaf::q_rt::par_bar_attach(b) };
}

#[inline]
pub(crate) unsafe fn sift_r3_host_par_barrier_detach(b: *mut c_void) {
    unsafe { crate::crt::host::leaf::q_rt::par_bar_detach(b) };
}

pub(crate) unsafe fn sift_r3_host_par_barrier_arrive_wait(
    b: *mut c_void,
    wait_event: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_arrive_wait(b, u64::from(wait_event), err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_par_cv_broadcast(b: *mut c_void) {
    unsafe { crate::crt::host::leaf::q_rt::par_cv_bcast(b) };
}

#[inline]
pub(crate) unsafe fn sift_r3_host_par_cv_prepare(b: *mut c_void) {
    unsafe { crate::crt::host::leaf::q_rt::par_cv_prep(b) };
}

pub(crate) unsafe fn sift_r3_host_par_cv_sleep(
    b: *mut c_void,
    wait_event: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_sleep_joined(b, u64::from(wait_event), err) }
}

#[inline]
pub(crate) fn sift_r3_host_par_cv_cancel() {
    crate::crt::host::leaf::q_rt::par_cv_cancel();
}

pub(crate) unsafe fn sift_r3_host_par_wait_workers_finish(
    pcxt: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_wait_workers(pcxt, err) }
}

pub(crate) unsafe fn sift_r3_host_par_launch_core(
    ldr: *mut HostParallelLeader,
    what: *const c_char,
    index: *mut c_void,
    _nworkers: i32,
    out_attached: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_attached, |result| {
            crate::crt::host::leaf::op_par::par_launch_core(ldr, what, index, result, err)
        })
    }
}

pub(crate) fn sift_crt_par_members_exit() {
    sift_rs_r3_par_members_exit();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_enter(concurrent: bool) -> *mut HostParallelLeader {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            super::return_value(out, |result| {
                crate::crt::host::leaf::op_par::par_enter(u64::from(concurrent), result, eb)
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_setup(
    ldr: *mut HostParallelLeader,
    worker: *const c_char,
    nworkers: c_int,
    shared_size: usize,
    parts_size: usize,
    snapshot: *mut sift_abi::HostSnap,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            super::return_value(out, |result| {
                crate::crt::host::leaf::op_par::par_setup(
                    ldr,
                    worker.cast_mut().cast(),
                    snapshot.cast(),
                    shared_size as u64,
                    parts_size as u64,
                    i64::from(nworkers),
                    result,
                    eb,
                )
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_launch_workers(ldr: *mut HostParallelLeader) -> c_int {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0, |out, eb| {
            super::return_value(out, |result| {
                crate::crt::host::leaf::op_par::par_launch_wrk(ldr, result, eb)
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_launch(
    ldr: *mut HostParallelLeader,
    what: *const c_char,
    index: *mut HostRel,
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
pub unsafe extern "C" fn sift_par_wait(ldr: *mut HostParallelLeader) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::crt::host::leaf::op_par::par_wait(ldr, eb)
        })
    };
}

pub unsafe fn sift_par_terminate(ldr: *mut HostParallelLeader) {
    unsafe { crate::crt::host::leaf::q_rt::terminate_workers(ldr, false) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_stop(ldr: *mut HostParallelLeader) {
    unsafe {
        super::pg::sift_crt_pg_hold_interrupts();
        crate::crt::host::leaf::q_rt::terminate_workers(ldr, true);
        super::pg::sift_crt_pg_resume_interrupts();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_end(ldr: *mut HostParallelLeader) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::crt::host::leaf::op_par::par_end(ldr, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_worker_begin(w: *mut c_void, toc: *mut c_void) {
    unsafe {
        crate::crt::host::misc::sift_parallel_check_build();
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::crt::host::leaf::op_par::par_wrk_begin(w, toc, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_worker_end(w: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::crt::host::leaf::op_par::par_wrk_end(w, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_barrier_init(b: *mut c_void) {
    unsafe { crate::crt::host::leaf::q_rt::par_bar_init(b) };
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
pub(crate) fn sift_r3_host_stmt_start_ts() -> i64 {
    unsafe { (super::pg_syms::GetCurrentStatementStartTimestamp() as u64) as i64 }
}

#[inline]
pub(crate) fn sift_r3_host_is_xact_state() -> bool {
    unsafe { super::pg_syms::IsTransactionState() }
}

#[inline]
pub(crate) fn sift_r3_host_register_syscache_cb(cacheid: i32) {
    crate::crt::host::leaf::q_rt::reg_syscache_cb(i64::from(cacheid));
}

pub(crate) fn sift_r3_host_rel_is_plain_slow(relid: u32, out_valid: &mut bool) -> bool {
    let mut valid = false;
    let plain = unsafe {
        crate::crt::host::leaf::q_rt::rel_is_plain_slow((&raw mut valid).cast(), i64::from(relid))
            != 0
    };
    *out_valid = valid;
    plain
}

#[inline]
pub(crate) fn sift_r3_host_ops_log_min_duration() -> i32 {
    unsafe { super::pg_syms::sift_log_min_duration }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_ops_emit_log(msg: *const c_char, hint: *const c_char) {
    unsafe { pg::sift_crt_pg_log(msg.cast(), core::ptr::null(), hint.cast()) };
}

#[inline]
pub(crate) fn sift_r3_host_ops_can_track_file() -> bool {
    crate::crt::host::leaf::q_rt::ops_can_track() != 0
}

#[inline]
pub(crate) unsafe fn sift_r3_host_ops_file_in_pending_deletes(loc: *const CRelFileLocator) -> bool {
    unsafe { crate::crt::host::leaf::q_rt::ops_in_pend_del(loc.cast()) != 0 }
}

pub(crate) fn sift_crt_dispatch_count() -> u64 {
    sift_rs_r3_dispatch_count()
}

pub(crate) fn sift_crt_dispatch_xact(ev: c_int, is_end: bool, is_pre_end: bool) {
    sift_rs_r3_dispatch_xact(ev, is_end, is_pre_end);
}

pub(crate) fn sift_crt_dispatch_subxact(ev: c_int, sub: u32, parent: u32) {
    sift_rs_r3_dispatch_subxact(ev, sub, parent);
}

pub(crate) fn sift_crt_dispatch_syscache(cacheid: c_int, hashval: u32) {
    sift_rs_r3_dispatch_syscache(cacheid, hashval);
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn sift_crt_dispatch_rel_is_plain(relid: u32) -> bool {
    sift_rs_r3_dispatch_rel_is_plain(relid)
}

pub(crate) extern "C" fn sift_crt_ops_xact_files_end(is_abort: bool) {
    sift_rs_r3_ops_xact_files_end(is_abort);
}

pub(crate) fn sift_crt_ops_subxact_files(is_abort: bool, sub: u32, parent: u32) {
    sift_rs_r3_ops_subxact_files(is_abort, sub, parent);
}

pub unsafe fn sift_dispatch_begin() {
    crate::crt::host::leaf::op_par::init_begin_dispatch();
}

pub unsafe fn sift_dispatch_end() {
    crate::crt::host::leaf::op_par::init_end_dispatch();
}

pub unsafe fn sift_index_retirement_begin() {
    crate::crt::host::leaf::q_rt::pg_index_retire_begin();
}

pub unsafe fn sift_ops_init() {
    crate::crt::host::leaf::op_par::init_ops();
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_check_maintain(relid: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let heap = crate::crt::host::leaf::q_rt::heap_of_rel(relid);
            let mut ok = false;
            let st = super::return_value(&mut ok, |result| {
                super::pg::sift_crt_pg_check_maintain(u64::from(relid), u64::from(heap), result, eb)
            });
            if st != SiftStatus::Ok || ok {
                return st;
            }
            crate::crt::host::sql_inspect::set_rel_priv_denied(relid, heap, true, eb)
        });
    }
}

pub unsafe fn sift_maint_context(cb: *mut c_void, indexoid: u32) {
    unsafe { crate::crt::host::leaf::q_rt::maint_ctx_push(cb, i64::from(indexoid)) };
}
