use super::leaf::queries;
use super::pg;
use super::sql_inspect;
use crate::abi::consts::SIFT_NJOBS;
use crate::crt::CRelFileLocator;
use crate::crt::dispatch::{sift_rs_r3_dispatch_count, sift_rs_r3_dispatch_rel_is_plain};
use crate::crt::host::cb_sql::CWorkerExtra;
use crate::crt::host::cb_sql::{index_retire_begin, par_members_exit_cb, syscache_cb, worker_exit_cb};
use crate::crt::host::pg_syms::sift_maint_aux_workers;
use crate::crt::host::pg_syms::{
    ACCESS_EXCLUSIVE_LOCK, ACCESS_SHARE_LOCK, CParCommonHead, CSiftParWorker, ROW_EXCLUSIVE_LOCK, SHARE_LOCK,
    SHARE_UPDATE_EXCLUSIVE_LOCK,
};
use crate::crt::host::pg_syms::{
    CSiftParLeader, ConditionVariableBroadcast, ConditionVariableInit, ConditionVariablePrepareToSleep,
    SIFT_MAINT_MAX_WORKERS, SiftDsmInitFn, sift_catalog, sift_dsm_try, sift_f2_pace_begin, sift_f2_pace_reset,
};
use crate::crt::host::{memory_transactions, shm_budget};
use crate::crt::ops_inspect::{sift_rs_r3_ops_subxact_files, sift_rs_r3_ops_xact_files_end};
use crate::crt::parbuild::{
    CParMember, sift_rs_r3_par_barrier_arrive, sift_rs_r3_par_barrier_await, sift_rs_r3_par_barrier_lead,
    sift_rs_r3_par_launch,
};
use crate::crt::worker::sift_rs_r3_worker_register;
use crate::crt::{progress, progress_ops};
use crate::csys::sql_api::opt_cstr;
use core::cell::Cell;
use core::ffi::CStr;
use core::ffi::{c_char, c_int, c_void};
use core::mem;
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::Ordering;
use core::sync::atomic::{AtomicU32, AtomicU64};
use sift_abi::handles::SiftParBarrier;
use sift_abi::{HostParallelLeader, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::frame::{global as pg_global, pg_result, pg_result_out};
use sift_pg_base::pg::types::LockMode;
use sift_pg_base::pg::xact;
use sift_pg_sys::pg::{ConditionVariable, ConditionVariableCancelSleep, ErrorContextCallback, ParallelContext};
const SIFT_PAR_KEY_SHARED: u64 = 1;
const SIFT_PAR_KEY_PARTS: u64 = 2;
const SIFT_PAR_KEY_SNAPSHOT: u64 = 3;
const SIFT_PAR_KEY_WALUSAGE: u64 = 4;
const SIFT_PAR_KEY_BUFFERUSAGE: u64 = 5;
const SIFT_PAR_KEY_PROGRESS: u64 = 6;
#[repr(C)]
struct CR3ParLeader {
    pub_ldr: CSiftParLeader,
    pushed_active: bool,
}
/// A leader that C or a caller of ours made with `sift_par_enter`.
fn leader<'a>(ldr: Option<&'a mut HostParallelLeader>) -> Option<&'a mut CSiftParLeader> {
    // SAFETY: the caller passes a live leader, and uses it from one thread.
    ldr.map(|ldr| unsafe { &mut *ptr::from_mut(ldr).cast() })
}
fn register_worker(
    job_name: &CStr,
    subject: Option<&CStr>,
    main_arg: usize,
    extra: &CWorkerExtra,
) -> Result<bool, SiftError> {
    let subject = subject.map_or(ptr::null(), CStr::as_ptr);
    // SAFETY: the texts are C strings or null, and the record is read during the call.
    let registered = unsafe {
        pg::sift_crt_pg_register_worker(
            job_name.as_ptr().cast_mut().cast(),
            subject.cast_mut().cast(),
            ptr::from_ref(extra).cast_mut().cast(),
            main_arg as u64,
            mem::size_of::<CWorkerExtra>() as u64,
        )?
    };
    Ok(registered != 0)
}
fn subject_database() -> Result<*mut c_char, SiftError> {
    // SAFETY: the name is a palloc'd copy, and so is the one that stands for a missing database.
    unsafe {
        let db = super::pg_syms::get_database_name(super::pg_syms::MyDatabaseId);
        if db.is_null() { pg::sift_crt_pg_strdup(c"db".as_ptr()) } else { Ok(db) }
    }
}
fn par_enter(concurrent: bool) -> Result<*mut HostParallelLeader, SiftError> {
    // SAFETY: the record is new and zeroed, in the memory of the transaction.
    unsafe {
        let rl = &mut *pg::sift_crt_pg_alloc_zero(ptr::null_mut(), mem::size_of::<CR3ParLeader>() as u64)?
            .cast::<CR3ParLeader>();
        rl.pushed_active = pg::sift_crt_pg_push_snapshot()?;
        rl.pub_ldr.snapshot = sift_pg_base::pg::guard(|| {
            if concurrent {
                sift_pg_sys::pg::RegisterSnapshot(sift_pg_sys::pg::GetTransactionSnapshot())
            } else {
                &raw mut sift_pg_sys::pg::SnapshotAnyData
            }
        })?
        .cast();
        sift_pg_base::pg::guard(|| sift_pg_sys::pg::EnterParallelMode())?;
        Ok((&raw mut rl.pub_ldr).cast())
    }
}
/// What `sift_par_setup` puts into the shared memory of a parallel run.
struct ParSetup<'a> {
    worker: &'a CStr,
    snapshot: *mut sift_abi::HostSnap,
    shared_size: usize,
    parts_size: usize,
    nworkers: c_int,
}
/// Makes the parallel context and its chunks; `false` when there is no memory for them.
fn par_setup(ldr: &mut CSiftParLeader, setup: &ParSetup<'_>) -> Result<bool, SiftError> {
    // SAFETY: the leader is live, and each chunk is written within the size it was asked with.
    unsafe {
        let wal_bytes = mem::size_of::<sift_pg_sys::pg::WalUsage>() * (setup.nworkers as usize);
        let buffer_bytes = mem::size_of::<sift_pg_sys::pg::BufferUsage>() * (setup.nworkers as usize);
        ldr.pcxt = sift_pg_base::pg::guard(|| {
            sift_pg_sys::pg::CreateParallelContext(c"pg_sift".as_ptr(), setup.worker.as_ptr(), setup.nworkers)
        })?
        .cast();
        let snap_sz =
            if setup.snapshot.is_null() { 0 } else { sift_pg_sys::pg::EstimateSnapshotSpace(setup.snapshot.cast()) };
        let prog = progress_ops::sift_progress_plan(setup.nworkers);
        let handle_sz = if prog.slot >= 0 { mem::size_of::<progress::CProgressHandle>() } else { 0 };
        let mut sizes = Vec::with_capacity(6);
        if handle_sz > 0 {
            sizes.push(handle_sz);
        }
        sizes.extend([setup.shared_size, setup.parts_size]);
        if snap_sz > 0 {
            sizes.push(snap_sz);
        }
        sizes.extend([wal_bytes, buffer_bytes]);
        let ok = sift_pg_base::pg::guard(|| {
            let pcxt = &mut *ldr.pcxt.cast::<ParallelContext>();
            let q = sift_pg_sys::pg::debug_query_string;
            let qlen = if q.is_null() { 0 } else { sift_pg_base::cstr::cstr_bytes(q).len() + 1 };
            let align32 = |sz: usize| (sz + 31) & !31;
            for &sz in &sizes {
                pcxt.estimator.space_for_chunks = pcxt.estimator.space_for_chunks.saturating_add(align32(sz));
            }
            if qlen > 0 {
                pcxt.estimator.space_for_chunks = pcxt.estimator.space_for_chunks.saturating_add(align32(qlen));
            }
            pcxt.estimator.number_of_keys =
                pcxt.estimator.number_of_keys.saturating_add(sizes.len() + usize::from(qlen > 0));
            sift_pg_sys::pg::InitializeParallelDSM(pcxt);
            if !pcxt.seg.is_null() && qlen > 0 {
                let dst = sift_pg_sys::pg::shm_toc_allocate(pcxt.toc, qlen).cast::<u8>();
                for (i, &b) in sift_pg_base::cstr::cstr_bytes(q).iter().enumerate() {
                    *dst.add(i) = b;
                }
                *dst.add(qlen - 1) = 0;
                sift_pg_sys::pg::shm_toc_insert(pcxt.toc, 0x5100_0000_0000_0006, dst.cast());
            }
            !pcxt.seg.is_null()
        })?;
        if !ok {
            crate::crt::progress_ops::sift_progress_launched(0);
            par_end(ldr);
            return Ok(false);
        }
        let chunk = |key: u64, bytes: usize| -> Result<*mut u8, SiftError> {
            Ok(sift_pg_base::pg::guard(|| {
                let toc = (*ldr.pcxt.cast::<ParallelContext>()).toc;
                let p = sift_pg_sys::pg::shm_toc_allocate(toc, bytes);
                sift_pg_sys::pg::shm_toc_insert(toc, key, p);
                p.cast()
            })?)
        };
        if prog.slot >= 0 {
            *chunk(SIFT_PAR_KEY_PROGRESS, handle_sz)?.cast::<progress::CProgressHandle>() = prog;
        }
        ldr.shared = chunk(SIFT_PAR_KEY_SHARED, setup.shared_size)?.cast();
        ldr.parts = chunk(SIFT_PAR_KEY_PARTS, setup.parts_size)?.cast();
        if snap_sz > 0 {
            let space = chunk(SIFT_PAR_KEY_SNAPSHOT, snap_sz)?;
            sift_pg_base::pg::guard(|| sift_pg_sys::pg::SerializeSnapshot(setup.snapshot.cast(), space.cast()))?;
        }
        ldr.walusage = chunk(SIFT_PAR_KEY_WALUSAGE, wal_bytes)?.cast();
        ldr.bufferusage = chunk(SIFT_PAR_KEY_BUFFERUSAGE, buffer_bytes)?.cast();
        Ok(true)
    }
}
fn launch_workers(ldr: &mut CSiftParLeader) -> Result<c_int, SiftError> {
    // SAFETY: the shared chunk of a set up leader begins with its common head.
    unsafe {
        let common = &mut *ldr.shared.cast::<CParCommonHead>();
        ldr.paced = super::pg_syms::sift_f2_pace_capture(common.pace.as_mut_ptr().cast());
        let n = sift_pg_base::pg::guard(|| {
            let pcxt = &mut *ldr.pcxt.cast::<ParallelContext>();
            sift_pg_sys::pg::LaunchParallelWorkers(ptr::from_mut(pcxt));
            let n = pcxt.nworkers_launched;
            #[cfg(feature = "testing")]
            if n > 0 && sift_pg_sys::pg::errstart(sift_pg_sys::pg::DEBUG1, ptr::null()) {
                let _ = sift_pg_sys::pg::errmsg_internal(c"sift test: launched %d PG parallel helpers".as_ptr(), n);
                sift_pg_sys::pg::errfinish(ptr::null(), 0, ptr::null());
            }
            n
        })?;
        progress_ops::sift_progress_launched(n);
        #[cfg(feature = "testing")]
        {
            super::pg_syms::sift_test_par_workers = n;
        }
        ldr.aux_workers = n;
        sift_maint_aux_workers(n);
        Ok(n)
    }
}
/// How many workers the parallel context of a leader launched.
fn launched(ldr: &CSiftParLeader) -> usize {
    // SAFETY: the context of a leader is null or live.
    unsafe { ldr.pcxt.cast::<ParallelContext>().as_ref() }.map_or(0, |p| p.nworkers_launched.max(0) as usize)
}
fn par_wait(ldr: &mut CSiftParLeader) -> Result<(), SiftError> {
    if ldr.pcxt.is_null() {
        return Ok(());
    }
    // SAFETY: the leader is live, and its usage chunks hold one entry for each launched worker.
    unsafe {
        pg::sift_crt_pg_wait_workers(ldr.pcxt.cast())?;
        sift_maint_aux_workers(-ldr.aux_workers);
        ldr.aux_workers = 0;
        progress_ops::sift_progress_pause();
        let worker_wal = (0..launched(ldr)).fold(0u64, |sum, i| {
            let bu = ldr.bufferusage.cast::<sift_pg_sys::pg::BufferUsage>().add(i);
            let wu = ldr.walusage.cast::<sift_pg_sys::pg::WalUsage>().add(i);
            sift_pg_sys::pg::InstrAccumParallelQuery(bu, wu);
            sum.wrapping_add((*wu).wal_bytes)
        });
        if ldr.paced && worker_wal > 0 {
            super::pg_syms::sift_f2_pace_advance_wal(worker_wal);
        }
        progress_ops::sift_progress_resume();
        Ok(())
    }
}
fn par_end(ldr: &mut CSiftParLeader) {
    // SAFETY: a leader is the first member of the record that `par_enter` allocated.
    unsafe {
        let rl = &mut *ptr::from_mut(ldr).cast::<CR3ParLeader>();
        let snapshot = rl.pub_ldr.snapshot;
        let pushed = mem::take(&mut rl.pushed_active);
        let _ = ConditionVariableCancelSleep();
        if rl.pub_ldr.aux_workers > 0 {
            sift_maint_aux_workers(-rl.pub_ldr.aux_workers);
            rl.pub_ldr.aux_workers = 0;
        }
        if !rl.pub_ldr.pcxt.is_null() {
            let _ = pg::sift_crt_pg_parallel_destroy(rl.pub_ldr.pcxt.cast());
            rl.pub_ldr.pcxt = ptr::null_mut();
        }
        let _ = pg::sift_crt_pg_exit_parallel();
        if !snapshot.is_null() {
            let _ = pg::sift_crt_pg_drop_snapshot(snapshot.cast());
        }
        if pushed {
            let _ = pg::sift_crt_pg_pop_snapshot();
        }
    }
}
fn worker_begin(w: &mut CSiftParWorker, toc: core::ptr::NonNull<c_void>) -> Result<(), SiftError> {
    let toc = toc.as_ptr();
    // SAFETY: PostgreSQL gives the table of contents that `par_setup` filled in the leader.
    unsafe {
        sift_pg_base::pg::guard(|| {
            let q = sift_pg_sys::pg::shm_toc_lookup(toc.cast(), 0x5100_0000_0000_0006, true).cast();
            sift_pg_sys::pg::debug_query_string = q;
            sift_pg_sys::pg::pgstat_report_activity(sift_pg_sys::pg::STATE_RUNNING, q);
        })?;
        sift_pg_base::zero::zero_slice(w, 1);
        w.toc = toc.cast();
        let chunk = |key: u64, missing_ok: bool| -> Result<*mut u8, SiftError> {
            Ok(sift_pg_base::pg::guard(|| sift_pg_sys::pg::shm_toc_lookup(toc.cast(), key, missing_ok).cast())?)
        };
        let snapshot = chunk(SIFT_PAR_KEY_SNAPSHOT, true)?;
        w.shared = chunk(SIFT_PAR_KEY_SHARED, false)?.cast();
        w.parts = chunk(SIFT_PAR_KEY_PARTS, false)?.cast();
        let common = &*w.shared.cast::<CParCommonHead>();
        open_worker_relations(w, common)?;
        w.restored = !snapshot.is_null();
        w.snapshot = sift_pg_base::pg::guard(|| {
            if snapshot.is_null() {
                &raw mut sift_pg_sys::pg::SnapshotAnyData
            } else {
                sift_pg_sys::pg::RegisterSnapshot(sift_pg_sys::pg::RestoreSnapshot(snapshot.cast()))
            }
        })?
        .cast();
        sift_pg_sys::pg::InstrStartParallelQuery();
        super::pg_syms::sift_f2_pace_attach_parallel(common.pace.as_ptr().cast());
        if let Ok(progress_chunk) = chunk(SIFT_PAR_KEY_PROGRESS, true)
            && !progress_chunk.is_null()
        {
            let handle = *progress_chunk.cast::<progress::CProgressHandle>();
            progress_ops::sift_progress_attach(handle, super::pg_syms::ParallelWorkerNumber + 1);
        }
        Ok(())
    }
}
/// Opens the table and the index that the leader named, in the locks it holds them in.
fn open_worker_relations(w: &mut CSiftParWorker, common: &CParCommonHead) -> Result<(), SiftError> {
    let default = |given: c_int, concurrent: c_int, exclusive: c_int| match given {
        0 if common.isconcurrent => concurrent,
        0 => exclusive,
        given => given,
    };
    w.heaplock = default(common.heaplock, SHARE_UPDATE_EXCLUSIVE_LOCK, SHARE_LOCK);
    w.indexlock = default(common.indexlock, ROW_EXCLUSIVE_LOCK, ACCESS_EXCLUSIVE_LOCK);
    (w.heap, w.index, w.info) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    // SAFETY: the relations that are opened here are closed by `worker_end`.
    unsafe {
        if common.heaprelid == 0 {
            w.index = crate::crt::host::open_relation(common.indexrelid, LockMode::ACCESS_SHARE)?.into_raw().cast();
            w.indexlock = ACCESS_SHARE_LOCK;
        } else if common.indexrelid == 0 {
            w.heaplock = if common.heaplock != 0 { common.heaplock } else { ROW_EXCLUSIVE_LOCK };
            w.heap = crate::crt::host::open_table(common.heaprelid, LockMode::from_raw(w.heaplock))?.into_raw().cast();
        } else {
            w.heap = crate::crt::host::open_table(common.heaprelid, LockMode::from_raw(w.heaplock))?.into_raw().cast();
            if common.heaprelid == common.indexrelid {
                w.index = w.heap;
                w.indexlock = 0;
            } else {
                let index =
                    crate::crt::host::leaf::op::open_index_lock(common.indexrelid, LockMode::from_raw(w.indexlock))?;
                w.index = index.into_raw().cast();
                w.info = pg::sift_crt_pg_build_info(w.index.cast(), u64::from(common.isconcurrent))?.cast();
            }
        }
    }
    Ok(())
}
fn worker_end(w: &mut CSiftParWorker) {
    // SAFETY: the worker record holds what `worker_begin` opened and registered.
    unsafe {
        super::pg_syms::sift_f2_pace_detach_parallel();
        progress_ops::sift_progress_detach();
        if !w.toc.is_null() {
            let chunk = |key| sift_pg_sys::pg::shm_toc_lookup(w.toc.cast(), key, true);
            let (buffers, wal) = (chunk(SIFT_PAR_KEY_BUFFERUSAGE), chunk(SIFT_PAR_KEY_WALUSAGE));
            if !buffers.is_null() && !wal.is_null() {
                let idx = super::pg_syms::ParallelWorkerNumber as usize;
                sift_pg_sys::pg::InstrEndParallelQuery(
                    buffers.cast::<sift_pg_sys::pg::BufferUsage>().add(idx),
                    wal.cast::<sift_pg_sys::pg::WalUsage>().add(idx),
                );
            }
        }
        if w.restored && !w.snapshot.is_null() {
            let _ = pg::sift_crt_pg_unregister_snapshot(w.snapshot.cast());
            w.snapshot = ptr::null_mut();
        }
        if !w.index.is_null() && w.index != w.heap {
            super::pg_syms::relation_close(w.index, w.indexlock);
            w.index = ptr::null_mut();
        }
        if !w.heap.is_null() {
            super::pg_syms::table_close(w.heap, w.heaplock);
            w.heap = ptr::null_mut();
        }
    }
}
super::host_fns! {
    pub(crate) fn sift_r3_host_worker_lease_ms() -> i32 => worker_lease_ms();
    pub(crate) fn sift_r3_host_worker_max_guc() -> i32 => unsafe { super::pg_syms::sift_max_maint_workers_val };
    pub(crate) fn sift_r3_host_worker_max_procs() -> i32 => unsafe { sift_pg_sys::pg::max_worker_processes };
    pub(crate) fn sift_r3_host_worker_bgw_type() -> Option<&'static CStr> => unsafe {
        sift_pg_sys::pg::MyBgworkerEntry.as_ref().and_then(|e| opt_cstr(e.bgw_type.as_ptr()))
    };
}

pub(crate) fn sift_r3_host_worker_log_refused(
    for_index: bool,
    job_name: &CStr,
    subject: Option<&CStr>,
    max_w: i32,
    running: i32,
    max_p: i32,
    hint: &CStr,
) {
    let name = job_name.to_str().unwrap_or_default();
    let subject = subject.and_then(|s| s.to_str().ok()).unwrap_or_default();
    let target = if for_index { format!("index \"{subject}\"") } else { subject.to_owned() };
    let msg = format!("sift: no background worker for {name} of {target}\0");
    let detail =
        format!("sift.max_maint_workers is {max_w} and {running} are running; max_worker_processes is {max_p}.\0");
    let msg_c = CStr::from_bytes_until_nul(msg.as_bytes()).unwrap_or(c"");
    let detail_c = CStr::from_bytes_until_nul(detail.as_bytes()).ok();
    pg::sift_crt_pg_log(msg_c, detail_c, Some(hint));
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
            *out = pg::sift_crt_pg_quote_ident(&*index)?.as_ptr();
            Ok(())
        })
    }
}
pub extern "C" fn sift_worker_subject_db() -> *mut c_char {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = subject_database()?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_worker_register(kind: c_int, subject: *const c_char, main_arg: usize) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = sift_rs_r3_worker_register(kind, opt_cstr(subject), main_arg)?;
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
    let layout = sift_pg_base::sys::pg_layout();
    let base = ptr::from_ref(b).cast::<u8>().cast_mut();
    // SAFETY: the barrier lives in shared memory while `b` does, and its words follow each other.
    unsafe {
        let joined = base.byte_add(layout.par_barrier_joined);
        let aborted = base.byte_add(layout.par_barrier_aborted);
        (&*joined.cast(), &*aborted.cast(), aborted.add(4).cast())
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
fn terminate_workers(ldr: &mut CSiftParLeader, wait: bool) {
    // SAFETY: the caller owns the leader and its parallel context.
    unsafe {
        let Some(pcxt) = ldr.pcxt.cast::<ParallelContext>().as_ref() else { return };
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
pub extern "C" fn sift_par_enter(concurrent: bool) -> *mut HostParallelLeader {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = par_enter(concurrent)?;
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
    // SAFETY: C passes a live leader, the name of its worker function and a snapshot or none.
    unsafe {
        pg_global::result_out(false, |out| {
            let worker = crate::csys::sql_api::opt_cstr(worker)
                .ok_or_else(|| SiftError::invariant("a parallel run without its worker function"))?;
            let setup = ParSetup { worker, snapshot, shared_size, parts_size, nworkers };
            let Some(ldr) = leader(ldr.as_mut()) else { return Ok(()) };
            *out = par_setup(ldr, &setup)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_par_launch_workers(ldr: *mut HostParallelLeader) -> c_int {
    unsafe {
        pg_global::result_out(0, |out| {
            let Some(ldr) = leader(ldr.as_mut()) else { return Ok(()) };
            *out = launch_workers(ldr)?;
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
            *out = sift_rs_r3_par_launch(&mut *ldr, opt_cstr(what), &*index, nworkers, phase.as_mut())?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_par_wait(ldr: *mut HostParallelLeader) {
    let Some(ldr) = leader(unsafe { ldr.as_mut() }) else { return };
    unsafe { pg_global::result(|| par_wait(ldr)) };
}
pub unsafe fn sift_par_terminate(ldr: *mut HostParallelLeader) {
    if let Some(ldr) = leader(unsafe { ldr.as_mut() }) {
        terminate_workers(ldr, false);
    }
}
pub unsafe fn sift_par_stop(ldr: *mut HostParallelLeader) {
    if let Some(ldr) = leader(unsafe { ldr.as_mut() }) {
        unsafe {
            super::pg::sift_crt_pg_hold_interrupts();
            terminate_workers(ldr, true);
            super::pg::sift_crt_pg_resume_interrupts();
        }
    }
}
pub unsafe extern "C" fn sift_par_end(ldr: *mut HostParallelLeader) {
    if let Some(ldr) = leader(unsafe { ldr.as_mut() }) {
        par_end(ldr);
    }
}
pub unsafe extern "C" fn sift_par_worker_begin(w: *mut sift_abi::handles::SiftParWorker, toc: *mut c_void) {
    // SAFETY: C passes the record of this worker and the table of contents PostgreSQL gave it.
    unsafe {
        crate::crt::host::misc::sift_parallel_check_build();
        if let (Some(w), Some(toc)) = (w.cast::<CSiftParWorker>().as_mut(), core::ptr::NonNull::new(toc)) {
            pg_global::result(|| worker_begin(w, toc));
        }
    }
}
pub unsafe extern "C" fn sift_par_worker_end(w: *mut sift_abi::handles::SiftParWorker) {
    // SAFETY: the record that `sift_par_worker_begin` filled.
    unsafe { worker_end(&mut *w.cast()) };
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
    unsafe { pg_global::result(|| sift_rs_r3_par_barrier_await(&mut *m, np, ev)) };
}
pub unsafe extern "C" fn sift_par_barrier_arrive(m: *mut CParMember, ev: u32) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = sift_rs_r3_par_barrier_arrive(&mut *m, ev)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_par_barrier_lead(m: *mut CParMember, ev: u32) {
    unsafe { pg_global::result(|| sift_rs_r3_par_barrier_lead(&mut *m, ev)) };
}
#[inline]
pub(crate) fn sift_r3_host_stmt_start_ts() -> i64 {
    sift_pg_sys::pg::GetCurrentStatementStartTimestamp()
}
#[inline]
pub(crate) fn sift_r3_host_is_xact_state() -> bool {
    sift_pg_sys::pg::IsTransactionState()
}
pub(crate) fn sift_r3_host_register_syscache_cb(cacheid: i32) {
    // SAFETY: the callback lives as long as the backend.
    unsafe { super::pg_syms::CacheRegisterSyscacheCallback(cacheid, syscache_cb, 0) };
}
/// Whether a table has nothing of ours; `out_valid` is false when the catalog does not know it.
pub(crate) fn sift_r3_host_rel_is_plain_slow(relid: u32, out_valid: &mut bool) -> bool {
    let Some((kind, has_subclass, relam, has_index, rel)) = pg::sift_crt_pg_rel_info(relid) else {
        *out_valid = false;
        return false;
    };
    *out_valid = true;
    // SAFETY: the relation stays open until `RelationClose`.
    unsafe {
        let rel = rel.as_ptr().cast::<u8>();
        let cat = &*sift_catalog();
        let mut plain = matches!(kind, b'r' | b'm') && !has_subclass && relam != cat.tbl_am;
        if plain && has_index {
            plain = match pg::sift_crt_pg_index_list(&*rel.cast::<HostRel>()) {
                Ok(oids) => {
                    let ours = |am| am == cat.am || am == cat.col_am || super::pg_syms::sift_am_oid_is_derived(am);
                    !oids.iter().any(|&id| ours(queries::relid_relam(id)))
                }
                Err(err) => {
                    sift_pg_base::kept::keep(err);
                    false
                }
            };
        }
        super::pg_syms::RelationClose(rel.cast());
        plain
    }
}
#[inline]
pub(crate) fn sift_r3_host_ops_log_min_duration() -> i32 {
    unsafe { super::pg_syms::sift_log_min_duration }
}
/// Logs the line in `msg`, which ends with a zero byte.
pub(crate) fn sift_r3_host_ops_emit_log(msg: &[c_char; 512], hint: Option<&CStr>) {
    // SAFETY: the buffer is zero terminated.
    let msg_c = unsafe { opt_cstr(msg.as_ptr()) }.unwrap_or(c"");
    pg::sift_crt_pg_log(msg_c, None, hint);
}
pub(crate) fn sift_r3_host_ops_can_track_file() -> bool {
    sift_pg_sys::pg::IsTransactionState()
        && !super::pg_syms::sift_catalog_absent()
        && super::pg_syms::sift_db_has_extension()
}
pub(crate) fn sift_r3_host_ops_file_in_pending_deletes(file: &CRelFileLocator) -> bool {
    // SAFETY: no Rust frame above holds anything that the jump of an error would leak.
    unsafe {
        pg_global::result_out(false, |found| {
            *found = xact::files_to_delete(false)?.contains(&*ptr::from_ref(file).cast());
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
pub fn sift_index_retirement_begin() {
    index_retire_begin();
}
pub(crate) use crate::crt::host::leaf::op_par::init_ops as sift_ops_init;
pub extern "C" fn sift_check_maintain(relid: u32) {
    unsafe {
        pg_global::result(|| {
            let heap = sql_inspect::heap_of_rel(relid);
            let mut missing = false;
            let allowed = sift_pg_base::pg::guard(|| {
                sift_pg_sys::pg::pg_class_aclcheck_ext(
                    heap,
                    sift_pg_sys::pg::GetUserId(),
                    sift_pg_sys::pg::ACL_MAINTAIN as sift_pg_sys::pg::AclMode,
                    &raw mut missing,
                ) == sift_pg_sys::pg::AclResult::ACLCHECK_OK
            })?;
            if allowed {
                return Ok(());
            }
            if missing {
                return Err(super::pg_err(
                    super::ERRCODE_UNDEFINED_TABLE,
                    &format!("relation with OID {relid} does not exist"),
                    None,
                    None,
                ));
            }
            Err(sql_inspect::rel_priv_denied_err(relid, heap, true))
        });
    }
}
unsafe extern "C-unwind" fn maint_errctx_cb(arg: *mut c_void) {
    // SAFETY: the name is a palloc'd copy.
    unsafe {
        let name = memory_transactions::sift_errctx_name(arg as usize as u32);
        if !name.is_null() {
            sift_pg_sys::pg::errcontext_msg(c"sift maintenance worker of index \"%s\"".as_ptr(), name);
            super::pg_syms::pfree(name.cast());
        }
    }
}
/// Names the index in the context of the errors of a maintenance worker, through an entry that outlives them.
pub unsafe fn sift_maint_context(entry: &mut MaybeUninit<ErrorContextCallback>, indexoid: u32) {
    // SAFETY: the caller keeps the entry for as long as the process runs.
    unsafe {
        let entry = entry.write(ErrorContextCallback {
            previous: super::pg_syms::error_context_stack.cast(),
            callback: Some(maint_errctx_cb),
            arg: ptr::without_provenance_mut(indexoid as usize),
        });
        super::pg_syms::error_context_stack = ptr::from_mut(entry).cast();
    }
}
super::host_fns! {
    pub(crate) fn sift_r3_host_worker_register_bgw(kind: i32, job_name: &CStr, subject: Option<&CStr>, main_arg: usize, slot: i32, claim: u64) -> Result<bool, SiftError> => register_worker(job_name, subject, main_arg, &CWorkerExtra { db: unsafe { super::pg_syms::MyDatabaseId }, kind, slot, claim });
    pub(crate) fn sift_r3_host_par_barrier_arrive_wait(b: &SiftParBarrier, wait_event: u32) -> Result<(), SiftError> => {
        Ok(sift_pg_base::pg::guard(|| unsafe {
            let _ = sift_pg_sys::pg::BarrierArriveAndWait(ptr::from_ref(b).cast_mut().cast(), wait_event);
        })?)
    };
    pub(crate) fn sift_r3_host_par_cv_sleep(b: &SiftParBarrier, wait_event: u32) -> Result<(), SiftError> => {
        Ok(sift_pg_base::pg::guard(|| unsafe {
            sift_pg_sys::pg::ConditionVariableSleep(barrier_words(b).2.cast(), wait_event);
        })?)
    };
    pub(crate) fn sift_r3_host_par_launch_core(ldr: &mut HostParallelLeader, what: &CStr, index: &HostRel, _nworkers: i32) -> Result<bool, SiftError> => {
        let Some(ldr) = leader(Some(ldr)) else { return Ok(false) };
        if launch_workers(ldr)? == 0 {
            return Ok(false);
        }
        sift_pg_base::pg::guard(|| unsafe {
            let pcxt = ldr.pcxt.cast::<ParallelContext>();
            if sift_pg_sys::pg::errstart(sift_pg_sys::pg::DEBUG1, ptr::null()) {
                let name = sift_pg_sys::pg::RelationGetRelationName(index.as_ptr().cast());
                let _ = sift_pg_sys::pg::errmsg_internal(
                    c"building %s index \"%s\" with %d parallel workers".as_ptr(),
                    what.as_ptr(),
                    name,
                    (*pcxt).nworkers_launched,
                );
                sift_pg_sys::pg::errfinish(ptr::null(), 0, ptr::null());
            }
            #[cfg(feature = "testing")]
            if crate::crt::host::pg_rt::test_dsm_fail_has(b"parallel_attach") {
                sift_pg_sys::pg::QueryCancelPending = 1;
                sift_pg_sys::pg::InterruptPending = 1;
            }
            sift_pg_sys::pg::WaitForParallelWorkersToAttach(pcxt);
        })?;
        Ok(true)
    };
}
