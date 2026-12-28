use super::leaf::{op_par, q_rt};
use super::pg;
use super::set_invariant;
use super::sql_inspect;
use crate::crt::dispatch::{sift_rs_r3_dispatch_count, sift_rs_r3_dispatch_rel_is_plain};
use crate::crt::ops_inspect::{sift_rs_r3_ops_subxact_files, sift_rs_r3_ops_xact_files_end};
use crate::crt::parbuild::{
    CParMember, sift_rs_r3_par_barrier_arrive, sift_rs_r3_par_barrier_await,
    sift_rs_r3_par_barrier_lead, sift_rs_r3_par_launch,
};
use crate::crt::worker::sift_rs_r3_worker_register;
use crate::crt::{CRelFileLocator, pg_rs_call};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64};
use sift_abi::{HostParallelLeader, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::common::pg_rs_call_out;
#[inline]
pub(crate) fn sift_r3_host_worker_slots() -> *mut AtomicU64 {
    q_rt::wrk_slots().cast()
}
#[inline]
pub(crate) fn sift_r3_host_worker_refused() -> *mut AtomicU64 {
    q_rt::wrk_refused().cast()
}
#[inline]
pub(crate) fn sift_r3_host_worker_lease_ms() -> i32 {
    q_rt::wrk_lease_ms() as i32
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
pub(crate) struct SiftR3HostWorkerRegisterBgwArgs<'a0, 'a1> {
    pub(crate) kind: i32,
    pub(crate) job_name: *const c_char,
    pub(crate) subject: *const c_char,
    pub(crate) main_arg: usize,
    pub(crate) slot: i32,
    pub(crate) claim: u64,
    pub(crate) out_ok: &'a0 mut bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_host_worker_register_bgw(
    SiftR3HostWorkerRegisterBgwArgs {
        kind,
        job_name,
        subject,
        main_arg,
        slot,
        claim,
        out_ok,
        err,
    }: SiftR3HostWorkerRegisterBgwArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        super::return_value(out_ok, |result| {
            op_par::wrk_reg_bgw(crate::crt::host::leaf::op_par::WrkRegBgwArgs {
                a_p0: job_name.cast_mut().cast(),
                a_p1: subject.cast_mut().cast(),
                a_u0: main_arg as u64,
                a_u1: claim,
                a_i0: i64::from(kind),
                a_i1: i64::from(slot),
                out_ret: result,
                err,
            })
        })
    }
}
pub(crate) struct SiftR3HostWorkerLogRefusedArgs {
    pub(crate) is_log: bool,
    pub(crate) for_index: bool,
    pub(crate) job_name: *const c_char,
    pub(crate) subject: *const c_char,
    pub(crate) max_w: i32,
    pub(crate) running: i32,
    pub(crate) max_p: i32,
    pub(crate) hint: *const c_char,
}
pub(crate) unsafe fn sift_r3_host_worker_log_refused(
    SiftR3HostWorkerLogRefusedArgs {
        is_log,
        for_index,
        job_name,
        subject,
        max_w,
        running,
        max_p,
        hint,
    }: SiftR3HostWorkerLogRefusedArgs,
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
pub(crate) use crate::crt::host::leaf::q_rt::wrk_queue_enter_io as sift_r3_host_worker_queue_enter_io;
pub(crate) use crate::crt::host::leaf::q_rt::wrk_reg_held_exit as sift_r3_host_worker_register_held_exit;
#[inline]
pub(crate) fn sift_r3_host_worker_nap_io(ms: i64) {
    if ms <= 0 {
        return;
    }
    unsafe {
        pg_global::call(|eb| crate::crt::small::sift_rs_r3_wait(0, ms, eb));
    }
}
pub unsafe extern "C" fn sift_worker_subject(index: *mut HostRel) -> *mut c_char {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |out, eb| {
            super::return_value(out, |result| {
                crate::crt::host::pg::sift_crt_pg_quote_ident(index.cast(), result, eb)
            })
        })
    }
}
pub unsafe extern "C" fn sift_worker_subject_db() -> *mut c_char {
    unsafe {
        pg_global::call_out(ptr::null_mut(), |out, eb| {
            super::return_value(out, |result| {
                crate::crt::host::leaf::op_par::wrk_subject_db(result, eb)
            })
        })
    }
}
pub unsafe extern "C" fn sift_worker_register(
    kind: c_int,
    subject: *const c_char,
    main_arg: usize,
) -> bool {
    unsafe {
        pg_global::call_out(false, |out, eb| {
            sift_rs_r3_worker_register(kind, subject, main_arg, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_worker_ok(index: *mut HostRel, job: c_int, start: i64) {
    unsafe {
        pg_rs_call(index, |err| {
            pg::sift_crt_pg_worker_ok(index, job, start, err)
        })
    };
}
pub(crate) use crate::crt::host::leaf::op_par::init_workers as sift_worker_init;
#[inline]
pub(crate) fn sift_r3_host_par_leader_participation() -> bool {
    unsafe { super::pg_syms::parallel_leader_participation }
}
pub(crate) use crate::crt::host::leaf::q_rt::par_reg_exit as sift_r3_host_par_register_exit;
pub(crate) unsafe fn sift_r3_host_par_barrier_ptrs(
    b: *mut u8,
    out_joined: &mut *mut AtomicU32,
    out_aborted: &mut *mut AtomicU32,
) {
    let mut ptrs = [ptr::null_mut::<c_void>(); 2];
    unsafe {
        pg::sift_crt_pg_barrier(b.cast_const().cast(), ptrs.as_mut_ptr().cast());
        *out_joined = ptrs[0].cast();
        *out_aborted = ptrs[1].cast();
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_host_par_barrier_attach(b: *mut u8) {
    unsafe { q_rt::par_bar_attach(b) };
}
#[inline]
pub(crate) unsafe fn sift_r3_host_par_barrier_detach(b: *mut u8) {
    unsafe { q_rt::par_bar_detach(b) };
}
pub(crate) unsafe fn sift_r3_host_par_barrier_arrive_wait(
    b: *mut u8,
    wait_event: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_arrive_wait(b.cast(), u64::from(wait_event), err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_host_par_cv_broadcast(b: *mut u8) {
    unsafe { q_rt::par_cv_bcast(b) };
}
#[inline]
pub(crate) unsafe fn sift_r3_host_par_cv_prepare(b: *mut u8) {
    unsafe { q_rt::par_cv_prep(b) };
}
pub(crate) unsafe fn sift_r3_host_par_cv_sleep(
    b: *mut u8,
    wait_event: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_sleep_joined(b.cast(), u64::from(wait_event), err) }
}
pub(crate) use crate::crt::host::leaf::q_rt::par_cv_cancel as sift_r3_host_par_cv_cancel;
pub(crate) unsafe fn sift_r3_host_par_wait_workers_finish(
    pcxt: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg::sift_crt_pg_wait_workers(pcxt.cast(), err) }
}
pub(crate) unsafe fn sift_r3_host_par_launch_core(
    ldr: *mut HostParallelLeader,
    what: *const c_char,
    index: *mut u8,
    _nworkers: i32,
    out_attached: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::return_value(out_attached, |result| {
            op_par::par_launch_core(ldr, what, index, result, err)
        })
    }
}
pub unsafe extern "C" fn sift_par_enter(concurrent: bool) -> *mut HostParallelLeader {
    unsafe {
        pg_global::call_out(ptr::null_mut(), |out, eb| {
            super::return_value(out, |result| {
                op_par::par_enter(u64::from(concurrent), result, eb)
            })
        })
    }
}
pub unsafe extern "C" fn sift_par_setup(
    ldr: *mut HostParallelLeader,
    worker: *const c_char,
    nworkers: c_int,
    shared_size: usize,
    parts_size: usize,
    snapshot: *mut sift_abi::HostSnap,
) -> bool {
    unsafe {
        pg_global::call_out(false, |out, eb| {
            super::return_value(out, |result| {
                op_par::par_setup(crate::crt::host::leaf::op_par::ParSetupArgs {
                    a_p0: ldr,
                    a_p1: worker.cast_mut().cast(),
                    a_p2: snapshot.cast(),
                    a_u0: shared_size as u64,
                    a_u1: parts_size as u64,
                    a_i0: i64::from(nworkers),
                    out_ret: result,
                    err: eb,
                })
            })
        })
    }
}
pub unsafe extern "C" fn sift_par_launch_workers(ldr: *mut HostParallelLeader) -> c_int {
    unsafe {
        pg_global::call_out(0, |out, eb| {
            super::return_value(out, |result| {
                crate::crt::host::leaf::op_par::par_launch_wrk(ldr, result, eb)
            })
        })
    }
}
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
pub unsafe extern "C" fn sift_par_wait(ldr: *mut HostParallelLeader) {
    unsafe { pg_global::call(|eb| crate::crt::host::leaf::op_par::par_wait(ldr, eb)) };
}
pub unsafe fn sift_par_terminate(ldr: *mut HostParallelLeader) {
    unsafe { q_rt::terminate_workers(ldr, false) };
}
pub unsafe fn sift_par_stop(ldr: *mut HostParallelLeader) {
    unsafe {
        super::pg::sift_crt_pg_hold_interrupts();
        q_rt::terminate_workers(ldr, true);
        super::pg::sift_crt_pg_resume_interrupts();
    }
}
pub unsafe extern "C" fn sift_par_end(ldr: *mut HostParallelLeader) {
    unsafe { pg_global::call(|eb| crate::crt::host::leaf::op_par::par_end(ldr, eb)) };
}
pub unsafe extern "C" fn sift_par_worker_begin(
    w: *mut sift_abi::handles::SiftParWorker,
    toc: *mut c_void,
) {
    let w: *mut u8 = w.cast();
    unsafe {
        crate::crt::host::misc::sift_parallel_check_build();
        pg_global::call(|eb| crate::crt::host::leaf::op_par::par_wrk_begin(w, toc.cast(), eb));
    }
}
pub unsafe extern "C" fn sift_par_worker_end(w: *mut sift_abi::handles::SiftParWorker) {
    let w: *mut u8 = w.cast();
    unsafe { pg_global::call(|eb| crate::crt::host::leaf::op_par::par_wrk_end(w, eb)) };
}
pub unsafe extern "C" fn sift_par_barrier_init(b: *mut sift_abi::handles::SiftParBarrier) {
    let b: *mut u8 = b.cast();
    unsafe { q_rt::par_bar_init(b) };
}
pub unsafe extern "C" fn sift_par_barrier_await(m: *mut CParMember, np: c_int, ev: u32) {
    unsafe { pg_global::call(|eb| sift_rs_r3_par_barrier_await(m, np, ev, eb)) };
}
pub unsafe extern "C" fn sift_par_barrier_arrive(m: *mut CParMember, ev: u32) -> bool {
    unsafe {
        pg_global::call_out(false, |out, eb| {
            sift_rs_r3_par_barrier_arrive(m, ev, out, eb)
        })
    }
}
pub unsafe extern "C" fn sift_par_barrier_lead(m: *mut CParMember, ev: u32) {
    unsafe { pg_global::call(|eb| sift_rs_r3_par_barrier_lead(m, ev, eb)) };
}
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
    q_rt::reg_syscache_cb(i64::from(cacheid));
}
pub(crate) fn sift_r3_host_rel_is_plain_slow(relid: u32, out_valid: &mut bool) -> bool {
    let mut valid = false;
    let plain = unsafe { q_rt::rel_is_plain_slow((&raw mut valid).cast(), i64::from(relid)) != 0 };
    *out_valid = valid;
    plain
}
#[inline]
pub(crate) fn sift_r3_host_ops_log_min_duration() -> i32 {
    unsafe { super::pg_syms::sift_log_min_duration }
}
#[inline]
pub(crate) unsafe fn sift_r3_host_ops_emit_log(msg: *const c_char, hint: *const c_char) {
    unsafe { pg::sift_crt_pg_log(msg.cast(), ptr::null(), hint.cast()) };
}
#[inline]
pub(crate) fn sift_r3_host_ops_can_track_file() -> bool {
    q_rt::ops_can_track() != 0
}
#[inline]
pub(crate) unsafe fn sift_r3_host_ops_file_in_pending_deletes(loc: *const CRelFileLocator) -> bool {
    unsafe { q_rt::ops_in_pend_del(loc.cast()) != 0 }
}
pub(crate) fn sift_crt_dispatch_count() -> u64 {
    sift_rs_r3_dispatch_count()
}
pub(crate) extern "C" fn sift_crt_dispatch_rel_is_plain(relid: u32) -> bool {
    sift_rs_r3_dispatch_rel_is_plain(relid)
}
pub(crate) fn sift_crt_ops_xact_files_end(is_abort: bool) {
    sift_rs_r3_ops_xact_files_end(is_abort);
}
pub(crate) fn sift_crt_ops_subxact_files(is_abort: bool, sub: u32, parent: u32) {
    sift_rs_r3_ops_subxact_files(is_abort, sub, parent);
}
pub(crate) use crate::crt::host::leaf::op_par::init_begin_dispatch as sift_dispatch_begin;
pub(crate) use crate::crt::host::leaf::op_par::init_end_dispatch as sift_dispatch_end;
pub unsafe fn sift_index_retirement_begin() {
    q_rt::pg_index_retire_begin();
}
pub(crate) use crate::crt::host::leaf::op_par::init_ops as sift_ops_init;
pub unsafe extern "C" fn sift_check_maintain(relid: u32) {
    unsafe {
        pg_global::call(|eb| {
            let heap = crate::crt::host::leaf::q_rt::heap_of_rel(relid);
            let mut ok = false;
            let st = super::return_value(&mut ok, |result| {
                super::pg::sift_crt_pg_check_maintain(u64::from(relid), u64::from(heap), result, eb)
            });
            if st != SiftStatus::Ok || ok {
                return st;
            }
            sql_inspect::set_rel_priv_denied(relid, heap, true, eb)
        });
    }
}
pub unsafe fn sift_maint_context(cb: *mut u8, indexoid: u32) {
    unsafe { q_rt::maint_ctx_push(cb, i64::from(indexoid)) };
}
