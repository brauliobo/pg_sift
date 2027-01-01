use super::leaf::{op_par, queries};
use crate::abi::consts::SIFT_NJOBS;
use crate::crt::host::cb_sql::{index_retire_begin, par_members_exit_cb, syscache_cb, worker_exit_cb};
use crate::crt::host::pg_syms::{
    CSiftParLeader, ConditionVariableBroadcast, ConditionVariableInit, ConditionVariablePrepareToSleep,
    SIFT_MAINT_MAX_WORKERS, SiftDsmInitFn, sift_catalog, sift_dsm_try, sift_f2_pace_begin, sift_f2_pace_reset,
};
use crate::crt::host::{memory_transactions, shm_budget};
use core::cell::Cell;
use core::ffi::CStr;
use core::sync::atomic::Ordering;
use sift_abi::handles::SiftParBarrier;
use sift_pg_base::pg::xact;
use sift_pg_sys::pg::{ConditionVariable, ConditionVariableCancelSleep, ErrorContextCallback, ParallelContext};
use super::pg;
use super::sql_inspect;
use crate::crt::CRelFileLocator;
use crate::crt::dispatch::{sift_rs_r3_dispatch_count, sift_rs_r3_dispatch_rel_is_plain};
use crate::crt::ops_inspect::{sift_rs_r3_ops_subxact_files, sift_rs_r3_ops_xact_files_end};
use crate::crt::parbuild::{
    CParMember, sift_rs_r3_par_barrier_arrive, sift_rs_r3_par_barrier_await, sift_rs_r3_par_barrier_lead,
    sift_rs_r3_par_launch,
};
use crate::crt::worker::sift_rs_r3_worker_register;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64};
use sift_abi::{HostParallelLeader, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::frame::{global as pg_global, pg_result, pg_result_out};
super::host_fns! {
    pub(crate) fn sift_r3_host_worker_lease_ms() -> i32 => worker_lease_ms();
    pub(crate) fn sift_r3_host_worker_max_guc() -> i32 => unsafe { super::pg_syms::sift_max_maint_workers_val };
    pub(crate) fn sift_r3_host_worker_max_procs() -> i32 => unsafe { super::pg_syms::max_worker_processes };
    pub(crate) fn sift_r3_host_worker_bgw_type() -> *const c_char => unsafe { pg::sift_crt_pg_worker_type() };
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
            let target = if for_index { format!("index \"{subject}\"") } else { subject.to_owned() };
            let msg = format!("sift: no background worker for {name} of {target}\0");
            let detail = format!(
                "sift.max_maint_workers is {max_w} and {running} are running; max_worker_processes is {max_p}.\0"
            );
            pg::sift_crt_pg_log(msg.as_ptr().cast(), detail.as_ptr().cast(), hint.cast());
        }
    }
}
sift_pg_base::pg_backend_local! {
    static WORKER_SLOTS: Cell<Option<&'static [AtomicU64; SIFT_MAINT_MAX_WORKERS]>> = const { Cell::new(None) };
    static WORKER_REFUSED: Cell<Option<&'static [AtomicU64; SIFT_NJOBS]>> = const { Cell::new(None) };
}
/// The counters of the segment `name`, or `fallback` of this backend when there is no room for it.
fn shared_counters<const N: usize>(
    name: &CStr,
    init: SiftDsmInitFn,
    fallback: &'static [AtomicU64; N],
) -> &'static [AtomicU64; N] {
    // SAFETY: the segment holds `N` counters that start at zero, and stays mapped while the backend lives.
    unsafe { sift_dsm_try(name.as_ptr(), N * 8, init).cast::<[AtomicU64; N]>().as_ref() }.unwrap_or(fallback)
}
pub(crate) fn sift_r3_host_worker_slots() -> &'static [AtomicU64; SIFT_MAINT_MAX_WORKERS] {
    static LOCAL: [AtomicU64; SIFT_MAINT_MAX_WORKERS] = [const { AtomicU64::new(0) }; SIFT_MAINT_MAX_WORKERS];
    let init = queries::zero_init::<[u64; SIFT_MAINT_MAX_WORKERS], 8>;
    let table = WORKER_SLOTS.get().unwrap_or_else(|| shared_counters(c"sift_workers_2", init, &LOCAL));
    WORKER_SLOTS.set(Some(table));
    table
}
pub(crate) fn sift_r3_host_worker_refused() -> &'static [AtomicU64; SIFT_NJOBS] {
    static LOCAL: [AtomicU64; SIFT_NJOBS] = [const { AtomicU64::new(0) }; SIFT_NJOBS];
    let init = queries::zero_init::<[u64; SIFT_NJOBS], 8>;
    let table = WORKER_REFUSED.get().unwrap_or_else(|| shared_counters(c"sift_refused_2", init, &LOCAL));
    WORKER_REFUSED.set(Some(table));
    table
}
fn worker_lease_ms() -> i32 {
    #[cfg(feature = "testing")]
    // SAFETY: a setting of this backend.
    let ms = unsafe { super::pg_syms::sift_test_worker_lease_ms };
    #[cfg(not(feature = "testing"))]
    let ms = 0;
    ms as i32
}
pub(crate) fn sift_r3_host_worker_queue_enter_io() {
    sift_f2_pace_reset();
    sift_f2_pace_begin();
}
pub(crate) fn sift_r3_host_worker_register_held_exit() {
    // SAFETY: the callback lives as long as the backend.
    unsafe { shm_budget::sift_shm_register_before_exit(worker_exit_cb, 0) };
}
#[inline]
pub(crate) fn sift_r3_host_worker_nap_io(ms: i64) {
    if ms <= 0 {
        return;
    }
    unsafe {
        pg_global::result(|| crate::crt::small::sift_rs_r3_wait(0, ms));
    }
}
pub unsafe fn sift_worker_subject(index: *mut HostRel) -> *mut c_char {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |out| {
            *out = pg::sift_crt_pg_quote_ident(index.cast())?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_worker_subject_db() -> *mut c_char {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = crate::crt::host::leaf::op_par::wrk_subject_db()?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_worker_register(kind: c_int, subject: *const c_char, main_arg: usize) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = sift_rs_r3_worker_register(kind, subject, main_arg)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_worker_ok(index: *mut HostRel, job: c_int, start: i64) {
    unsafe { pg_result(index, || pg::sift_crt_pg_worker_ok(index, job, start)) };
}
pub(crate) use crate::crt::host::leaf::op_par::init_workers as sift_worker_init;
#[inline]
pub(crate) fn sift_r3_host_par_leader_participation() -> bool {
    unsafe { sift_pg_sys::pg::parallel_leader_participation }
}
pub(crate) fn sift_r3_host_par_register_exit() {
    // SAFETY: the callback lives as long as the backend.
    unsafe { shm_budget::sift_shm_register_before_exit(par_members_exit_cb, 0) };
}
/// The two counters of a barrier of ours, and its condition variable behind the second.
fn barrier_words(b: &SiftParBarrier) -> (&AtomicU32, &AtomicU32, *mut ConditionVariable) {
    let mut ptrs = [ptr::null_mut::<u8>(); 2];
    // SAFETY: the barrier lives in shared memory while `b` does, and its words follow each other.
    unsafe {
        pg::sift_crt_pg_barrier(ptr::from_ref(b).cast(), ptrs.as_mut_ptr().cast());
        (&*ptrs[0].cast(), &*ptrs[1].cast(), ptrs[1].add(4).cast())
    }
}
pub(crate) fn sift_r3_host_par_barrier_ptrs(b: &SiftParBarrier) -> (&AtomicU32, &AtomicU32) {
    let (joined, aborted, _) = barrier_words(b);
    (joined, aborted)
}
pub(crate) fn sift_r3_host_par_barrier_attach(b: &SiftParBarrier) {
    // SAFETY: a barrier of ours begins with the one of PostgreSQL, and it is initialised.
    unsafe { super::pg_syms::BarrierAttach(ptr::from_ref(b).cast_mut().cast()) };
}
pub(crate) fn sift_r3_host_par_barrier_detach(b: &SiftParBarrier) {
    // SAFETY: as above.
    unsafe { super::pg_syms::BarrierDetach(ptr::from_ref(b).cast_mut().cast()) };
}
pub(crate) fn sift_r3_host_par_cv_broadcast(b: &SiftParBarrier) {
    // SAFETY: the condition variable of an initialised barrier.
    unsafe { ConditionVariableBroadcast(barrier_words(b).2.cast()) };
}
pub(crate) fn sift_r3_host_par_cv_prepare(b: &SiftParBarrier) {
    // SAFETY: as above.
    unsafe { ConditionVariablePrepareToSleep(barrier_words(b).2.cast()) };
}
pub(crate) fn sift_r3_host_par_cv_cancel() {
    // SAFETY: it leaves the queue this backend is in, if any.
    let _ = unsafe { ConditionVariableCancelSleep() };
}
/// PostgreSQL's `ParallelWorkerInfo`, which the bindings leave opaque.
#[repr(C)]
struct WorkerInfo {
    bgwhandle: *mut c_void,
    error_mqh: *mut c_void,
}
/// Asks the workers of `ldr` to stop, and with `wait` returns only when they have.
unsafe fn terminate_workers(ldr: *mut HostParallelLeader, wait: bool) {
    // SAFETY: the caller owns the leader and its parallel context.
    unsafe {
        let Some(pcxt) = (*ldr.cast::<CSiftParLeader>()).pcxt.cast::<ParallelContext>().as_ref() else { return };
        let first = pcxt.worker.cast::<WorkerInfo>().cast_const();
        let workers = sift_pg_base::guard::opt_slice(first, pcxt.nworkers_launched.max(0) as usize);
        let handles = || workers.iter().map(|w| w.bgwhandle).filter(|h| !h.is_null());
        handles().for_each(|h| super::pg_syms::TerminateBackgroundWorker(h.cast()));
        if wait {
            handles().for_each(|h| {
                let _ = super::pg_syms::WaitForBackgroundWorkerShutdown(h.cast());
            });
        }
    }
}
pub unsafe extern "C" fn sift_par_enter(concurrent: bool) -> *mut HostParallelLeader {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = op_par::par_enter(u64::from(concurrent))?;
            Ok(())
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
        pg_global::result_out(false, |out| {
            *out = op_par::par_setup(
                ldr,
                crate::ffi_ptr(worker),
                snapshot.cast(),
                shared_size as u64,
                parts_size as u64,
                i64::from(nworkers),
            )?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_par_launch_workers(ldr: *mut HostParallelLeader) -> c_int {
    unsafe {
        pg_global::result_out(0, |out| {
            *out = crate::crt::host::leaf::op_par::par_launch_wrk(ldr)?;
            Ok(())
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
        pg_result_out(index, false, |out| {
            if !phase.is_null() && !(*phase).joined {
                return Err(SiftError::invariant("parallel build: leader must join the barrier before launch"));
            }
            *out = sift_rs_r3_par_launch(ldr, what, &*index, nworkers, phase)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_par_wait(ldr: *mut HostParallelLeader) {
    unsafe { pg_global::result(|| crate::crt::host::leaf::op_par::par_wait(ldr)) };
}
pub unsafe fn sift_par_terminate(ldr: *mut HostParallelLeader) {
    unsafe { terminate_workers(ldr, false) };
}
pub unsafe fn sift_par_stop(ldr: *mut HostParallelLeader) {
    unsafe {
        super::pg::sift_crt_pg_hold_interrupts();
        terminate_workers(ldr, true);
        super::pg::sift_crt_pg_resume_interrupts();
    }
}
pub unsafe extern "C" fn sift_par_end(ldr: *mut HostParallelLeader) {
    unsafe { crate::crt::host::leaf::op_par::par_end(ldr) };
}
pub unsafe extern "C" fn sift_par_worker_begin(w: *mut sift_abi::handles::SiftParWorker, toc: *mut c_void) {
    let w: *mut u8 = w.cast();
    unsafe {
        crate::crt::host::misc::sift_parallel_check_build();
        pg_global::result(|| crate::crt::host::leaf::op_par::par_wrk_begin(w, toc.cast()));
    }
}
pub unsafe extern "C" fn sift_par_worker_end(w: *mut sift_abi::handles::SiftParWorker) {
    unsafe { crate::crt::host::leaf::op_par::par_wrk_end(w.cast()) };
}
pub unsafe extern "C" fn sift_par_barrier_init(b: *mut SiftParBarrier) {
    // SAFETY: C gives the shared memory of a new barrier.
    unsafe {
        super::pg_syms::BarrierInit(b.cast(), 0);
        let (joined, aborted, condition) = barrier_words(&*b);
        joined.store(0, Ordering::Relaxed);
        aborted.store(0, Ordering::Relaxed);
        ConditionVariableInit(condition.cast());
    }
}
pub unsafe extern "C" fn sift_par_barrier_await(m: *mut CParMember, np: c_int, ev: u32) {
    unsafe { pg_global::result(|| sift_rs_r3_par_barrier_await(m, np, ev)) };
}
pub unsafe extern "C" fn sift_par_barrier_arrive(m: *mut CParMember, ev: u32) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = sift_rs_r3_par_barrier_arrive(m, ev)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_par_barrier_lead(m: *mut CParMember, ev: u32) {
    unsafe { pg_global::result(|| sift_rs_r3_par_barrier_lead(m, ev)) };
}
#[inline]
pub(crate) fn sift_r3_host_stmt_start_ts() -> i64 {
    unsafe { (sift_pg_sys::pg::GetCurrentStatementStartTimestamp() as u64) as i64 }
}
#[inline]
pub(crate) fn sift_r3_host_is_xact_state() -> bool {
    unsafe { super::pg_syms::IsTransactionState() }
}
pub(crate) fn sift_r3_host_register_syscache_cb(cacheid: i32) {
    // SAFETY: the callback lives as long as the backend.
    unsafe { super::pg_syms::CacheRegisterSyscacheCallback(cacheid, syscache_cb, 0) };
}
/// Whether a table has nothing of ours; `out_valid` is false when the catalog does not know it.
pub(crate) fn sift_r3_host_rel_is_plain_slow(relid: u32, out_valid: &mut bool) -> bool {
    let mut o = [0u64; 5];
    // SAFETY: the record is writable; the relation it names stays open until `RelationClose`.
    unsafe {
        *out_valid = pg::sift_crt_pg_rel_info(relid, o.as_mut_ptr()) != 0;
        if !*out_valid {
            return false;
        }
        let (kind, has_subclass, relam, has_index) = (o[0] as u8, o[1] != 0, o[2] as u32, o[3] != 0);
        let rel = ptr::with_exposed_provenance_mut::<c_void>(o[4] as usize);
        let cat = &*sift_catalog();
        let mut plain = matches!(kind, b'r' | b'm') && !has_subclass && relam != cat.tbl_am;
        if plain && has_index {
            let mut list = rel;
            if let Ok(count) = pg::sift_crt_pg_index_list(list.cast(), (&raw mut list).cast())
                && count > 0
                && !list.is_null()
            {
                let ours = |am| am == cat.am || am == cat.col_am || super::pg_syms::sift_am_oid_is_derived(am);
                let oids = sift_pg_base::guard::opt_slice(list.cast_const().cast::<u32>(), count as usize);
                plain = !oids.iter().any(|&id| ours(queries::relid_relam(id)));
                super::pg_syms::pfree(list.cast());
            }
        }
        super::pg_syms::RelationClose(rel.cast());
        plain
    }
}
#[inline]
pub(crate) fn sift_r3_host_ops_log_min_duration() -> i32 {
    unsafe { super::pg_syms::sift_log_min_duration }
}
#[inline]
pub(crate) unsafe fn sift_r3_host_ops_emit_log(msg: *const c_char, hint: *const c_char) {
    unsafe { pg::sift_crt_pg_log(msg.cast(), ptr::null(), hint.cast()) };
}
pub(crate) fn sift_r3_host_ops_can_track_file() -> bool {
    // SAFETY: reads of the state of this backend.
    unsafe {
        super::pg_syms::IsTransactionState()
            && !super::pg_syms::sift_catalog_absent()
            && super::pg_syms::sift_db_has_extension()
    }
}
pub(crate) unsafe fn sift_r3_host_ops_file_in_pending_deletes(loc: *const CRelFileLocator) -> bool {
    // SAFETY: the caller passes a file, and no Rust frame above it holds anything.
    unsafe {
        pg_global::result_out(false, |found| {
            *found = xact::files_to_delete(false)?.contains(&*loc.cast());
            Ok(())
        })
    }
}
pub(crate) fn sift_crt_dispatch_count() -> u64 {
    sift_rs_r3_dispatch_count()
}
pub(crate) extern "C" fn sift_crt_dispatch_rel_is_plain(relid: u32) -> bool {
    sift_rs_r3_dispatch_rel_is_plain(relid)
}
pub(crate) fn sift_crt_ops_xact_files_end(is_abort: bool) -> Result<(), SiftError> {
    sift_rs_r3_ops_xact_files_end(is_abort)
}
pub(crate) fn sift_crt_ops_subxact_files(is_abort: bool, sub: u32, parent: u32) -> Result<(), SiftError> {
    sift_rs_r3_ops_subxact_files(is_abort, sub, parent)
}
pub(crate) use crate::crt::host::leaf::op_par::init_begin_dispatch as sift_dispatch_begin;
pub(crate) use crate::crt::host::leaf::op_par::init_end_dispatch as sift_dispatch_end;
pub unsafe fn sift_index_retirement_begin() {
    index_retire_begin();
}
pub(crate) use crate::crt::host::leaf::op_par::init_ops as sift_ops_init;
pub unsafe extern "C" fn sift_check_maintain(relid: u32) {
    unsafe {
        pg_global::result(|| {
            let heap = sql_inspect::heap_of_rel(relid);
            if super::pg::sift_crt_pg_check_maintain(u64::from(relid), u64::from(heap))? != 0 {
                return Ok(());
            }
            Err(sql_inspect::rel_priv_denied_err(relid, heap, true))
        });
    }
}
unsafe extern "C-unwind" fn maint_errctx_cb(arg: *mut c_void) {
    // SAFETY: the name is a palloc'd copy.
    unsafe {
        let name = memory_transactions::sift_errctx_name(arg as usize as u32);
        pg::sift_crt_pg_worker_context(name.cast());
        super::pg_syms::pfree(name.cast());
    }
}
/// Names the index in the context of the errors of a maintenance worker.
pub unsafe fn sift_maint_context(cb: *mut u8, indexoid: u32) {
    // SAFETY: `cb` is the storage of an `ErrorContextCallback` that outlives the worker's errors.
    unsafe {
        let entry = cb.cast::<ErrorContextCallback>();
        entry.write(ErrorContextCallback {
            previous: super::pg_syms::error_context_stack.cast(),
            callback: Some(maint_errctx_cb),
            arg: ptr::without_provenance_mut(indexoid as usize),
        });
        super::pg_syms::error_context_stack = entry.cast();
    }
}
super::host_fns! { unsafe
    pub(crate) fn sift_r3_host_worker_register_bgw(kind: i32, job_name: *const c_char, subject: *const c_char, main_arg: usize, slot: i32, claim: u64) -> Result<bool, SiftError> => op_par::wrk_reg_bgw(crate::ffi_ptr(job_name), crate::ffi_ptr(subject), main_arg as u64, claim, i64::from(kind), i64::from(slot)).map(|v| v != 0);
    pub(crate) fn sift_r3_host_par_barrier_arrive_wait(b: &SiftParBarrier, wait_event: u32) -> Result<(), SiftError> => pg::sift_crt_pg_arrive_wait(ptr::from_ref(b).cast_mut().cast(), u64::from(wait_event));
    pub(crate) fn sift_r3_host_par_cv_sleep(b: &SiftParBarrier, wait_event: u32) -> Result<(), SiftError> => pg::sift_crt_pg_sleep_joined(ptr::from_ref(b).cast_mut().cast(), u64::from(wait_event));
    pub(crate) fn sift_r3_host_par_wait_workers_finish(pcxt: *mut u8) -> Result<(), SiftError> => pg::sift_crt_pg_wait_workers(pcxt.cast());
    pub(crate) fn sift_r3_host_par_launch_core(ldr: *mut HostParallelLeader, what: *const c_char, index: *mut u8, _nworkers: i32) -> Result<bool, SiftError> => op_par::par_launch_core(ldr, what, index);
}
