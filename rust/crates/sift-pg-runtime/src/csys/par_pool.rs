pub use crate::abi::consts::SIFT_PAR_MAX_THREADS;
use crate::c::sift_host_limit_get;
pub(crate) use crate::crt::host::par::{
    sift_par_host_aux_workers, sift_par_host_check_interrupts, sift_par_host_colz_fini, sift_par_host_colz_init,
    sift_par_host_lease_clear, sift_par_host_lease_get, sift_par_host_max_parallel_workers,
    sift_par_host_max_per_gather, sift_par_host_my_procno, sift_par_host_parallel_scan_on, sift_par_host_register_exit,
    sift_par_host_should_cancel, sift_par_host_sigmask_pop, sift_par_host_sigmask_push, sift_par_host_usable,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering, fence};
use sift_host::SiftError;
use sift_pg_base::guard::call_host;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
pub const POOL_STACK_BYTES: usize = 512 * 1024;
pub const POOL_IDLE_SECONDS: i32 = 45;
pub const POOL_PRESSURE_IDLE_SEC: i32 = 1;
pub const PAR_LEASE_SHARDS: usize = 16;
pub const POOL_WAIT_POLL_MS: u64 = 10;
pub use sift_pg_f2_scope::shared::{SiftParJobFn, SiftParStopFn};
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CParLeaseShard {
    pub busy: AtomicU32,
}
/// Exact C-ABI mirror of `SiftParLease` in `src/core/par/par_host.c`.
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CParLease {
    pub shard: [CParLeaseShard; PAR_LEASE_SHARDS],
    pub live_threads: AtomicU32,
    pub reap_epoch: AtomicU32,
}
/// What the helpers run, and how they are told to stop early.
#[derive(Copy, Clone)]
struct Job {
    run: SiftParJobFn,
    stop: SiftParStopFn,
    ctx: *mut c_void,
}
// SAFETY: who starts a job passes an argument that its helpers may use.
unsafe impl Send for Job {}
impl Job {
    fn run(self, worker: c_int) {
        // SAFETY: the functions came with their argument, which stays valid until the job has ended.
        unsafe { (self.run)(worker, self.ctx) };
    }
    fn stop(self) {
        // SAFETY: as in `run`.
        unsafe { (self.stop)(self.ctx) };
    }
}
#[derive(Copy, Clone, Default)]
struct WorkerSlot {
    spawned: bool,
    retiring: bool,
    counted_live: bool,
}
struct PoolInner {
    workers: [WorkerSlot; SIFT_PAR_MAX_THREADS - 1],
    live: i32,
    leased: i32,
    lease_shard: i32,
    exit_registered: bool,
    shutdown: bool,
    epoch: u64,
    job: Option<Job>,
    active_n: i32,
    finished_n: i32,
    panicked: Option<SiftError>,
    idle_seconds: i32,
}
impl PoolInner {
    const fn new() -> Self {
        Self {
            workers: [WorkerSlot { spawned: false, retiring: false, counted_live: false }; SIFT_PAR_MAX_THREADS - 1],
            live: 0,
            leased: 0,
            lease_shard: 0,
            exit_registered: false,
            shutdown: false,
            epoch: 0,
            job: None,
            active_n: 0,
            finished_n: 0,
            panicked: None,
            idle_seconds: POOL_IDLE_SECONDS,
        }
    }
}
struct PoolState {
    mu: Mutex<PoolInner>,
    cv_done: Condvar,
    cv_work: Vec<Condvar>,
    busy_flag: AtomicBool,
    shutdown_flag: AtomicBool,
    lease_ptr: AtomicPtr<CParLease>,
}
impl PoolState {
    fn new() -> Self {
        let mut cv_work = Vec::with_capacity(SIFT_PAR_MAX_THREADS - 1);
        for _ in 0..(SIFT_PAR_MAX_THREADS - 1) {
            cv_work.push(Condvar::new());
        }
        Self {
            mu: Mutex::new(PoolInner::new()),
            cv_done: Condvar::new(),
            cv_work,
            busy_flag: AtomicBool::new(false),
            shutdown_flag: AtomicBool::new(false),
            lease_ptr: AtomicPtr::new(ptr::null_mut()),
        }
    }
}
impl PoolState {
    fn lock(&self) -> MutexGuard<'_, PoolInner> {
        self.mu.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// The counters that all sessions share, once this process has attached them.
    fn lease(&self) -> Option<&'static CParLease> {
        // SAFETY: the shared table stays mapped until the process ends, and only its atomics change.
        unsafe { self.lease_ptr.load(Ordering::Acquire).as_ref() }
    }
    fn attach_lease(&self) -> Option<&'static CParLease> {
        self.lease().or_else(|| {
            self.lease_ptr.store(sift_par_host_lease_get(), Ordering::Release);
            self.lease()
        })
    }
}
/// The pool of this process. A forked child starts with a new one, for it has no threads.
static POOL_PTR: AtomicPtr<PoolState> = AtomicPtr::new(ptr::null_mut());
fn pool() -> &'static PoolState {
    let known = POOL_PTR.load(Ordering::Acquire);
    // SAFETY: the pointer is null or a pool that is never freed.
    unsafe { known.as_ref() }.unwrap_or_else(|| {
        let fresh = Box::leak(Box::new(PoolState::new()));
        POOL_PTR.store(fresh, Ordering::Release);
        fresh
    })
}
#[inline]
fn lease_total_busy(l: &CParLease) -> u32 {
    let mut sum = 0u32;
    let lease = l;
    for sh in &lease.shard {
        sum = sum.wrapping_add(sh.busy.load(Ordering::Relaxed));
    }
    sum
}
#[inline]
fn cluster_live_cap() -> u32 {
    let mpw = sift_par_host_max_parallel_workers();
    (mpw.saturating_mul(2)).max(16) as u32
}
fn lease_take(want: i32) -> (i32, i32) {
    let sh = sift_par_host_my_procno() as usize & (PAR_LEASE_SHARDS - 1);
    let mpw = sift_par_host_max_parallel_workers();
    // SAFETY: the name is a C string.
    let limit = unsafe { sift_host_limit_get(c"pool_helpers".as_ptr(), SIFT_PAR_MAX_THREADS as i64 - 1) } as i32;
    let Some(lease) = pool().attach_lease() else { return (0, sh as i32) };
    let mut got = want.min(limit).min(mpw - lease_total_busy(lease) as i32);
    if got <= 0 {
        return (0, sh as i32);
    }
    lease.shard[sh].busy.fetch_add(got as u32, Ordering::SeqCst);
    fence(Ordering::SeqCst);
    let excess = got.min(lease_total_busy(lease) as i32 - mpw);
    if excess > 0 {
        lease.shard[sh].busy.fetch_sub(excess as u32, Ordering::SeqCst);
        got -= excess;
    }
    (got, sh as i32)
}
fn lease_give(sh: i32, n: i32) {
    if n > 0
        && let Some(lease) = pool().lease()
    {
        lease.shard[sh as usize].busy.fetch_sub(n as u32, Ordering::SeqCst);
    }
}
fn live_thread_reserve() -> bool {
    let Some(lease) = pool().attach_lease() else { return true };
    let cap = cluster_live_cap();
    let more = |live| (live < cap).then_some(live + 1);
    let reserved = lease.live_threads.try_update(Ordering::AcqRel, Ordering::Relaxed, more).is_ok();
    if !reserved {
        lease.reap_epoch.fetch_add(1, Ordering::AcqRel);
    }
    reserved
}
fn live_thread_release() {
    if let Some(lease) = pool().lease() {
        lease.live_threads.fetch_sub(1, Ordering::AcqRel);
    }
}
fn effective_idle_seconds(idle_seconds: i32) -> i32 {
    let live = pool().lease().map_or(0, |lease| lease.live_threads.load(Ordering::Relaxed));
    if live > sift_par_host_max_parallel_workers().max(1) as u32 {
        return idle_seconds.min(POOL_PRESSURE_IDLE_SEC);
    }
    idle_seconds
}
fn worker_main(slot_idx: usize) {
    sift_pg_base::backend_cell::mark_pool_worker();
    let id = (slot_idx + 1) as i32;
    let p = pool();
    let mut seen = 0u64;
    sift_par_host_colz_init();
    let mut guard = p.lock();
    loop {
        let reap_epoch = || p.lease().map_or(0, |lease| lease.reap_epoch.load(Ordering::Relaxed));
        let reap_seen = reap_epoch();
        let wait_sec = effective_idle_seconds(guard.idle_seconds);
        let deadline = Instant::now() + Duration::from_secs(wait_sec.max(0) as u64);
        let mut timed_out = false;
        while !guard.shutdown
            && !(p.busy_flag.load(Ordering::Acquire) && guard.epoch != seen && id < guard.active_n)
            && !timed_out
        {
            if reap_epoch() != reap_seen {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let rem = deadline.saturating_duration_since(now);
            let (g, wait_res) = p.cv_work[slot_idx].wait_timeout(guard, rem).unwrap_or_else(|e| e.into_inner());
            guard = g;
            if wait_res.timed_out() {
                timed_out = true;
            }
        }
        if guard.shutdown || !(p.busy_flag.load(Ordering::Acquire) && guard.epoch != seen && id < guard.active_n) {
            break;
        }
        seen = guard.epoch;
        let job = guard.job;
        drop(guard);
        if let Some(job) = job {
            job.run(id);
        }
        let panicked = sift_pg_base::kept::take();
        if panicked.is_some()
            && let Some(job) = job
        {
            job.stop();
        }
        guard = p.lock();
        guard.panicked = guard.panicked.take().or(panicked);
        guard.finished_n += 1;
        if guard.finished_n == guard.active_n - 1 {
            p.cv_done.notify_one();
        }
    }
    guard.workers[slot_idx].retiring = true;
    drop(guard);
    sift_par_host_colz_fini();
    let mut guard = p.lock();
    if guard.workers[slot_idx].counted_live {
        live_thread_release();
        guard.workers[slot_idx].counted_live = false;
    }
    guard.workers[slot_idx].spawned = false;
    guard.workers[slot_idx].retiring = false;
    guard.live -= 1;
    if guard.live == 0 {
        p.cv_done.notify_all();
    }
}
fn pool_create_locked(guard: &mut PoolInner, helpers: i32) -> i32 {
    unsafe {
        let target = (helpers.max(0) as usize).min(SIFT_PAR_MAX_THREADS - 1);
        let mut n = guard.workers[..target].iter().take_while(|w| w.spawned && !w.retiring).count();
        if n == target || guard.workers[n].retiring {
            return n as i32;
        }
        #[cfg(feature = "testing")]
        let before = guard.live;
        let mut saved_mask = [0u8; 256];
        let masked = sift_par_host_sigmask_push(saved_mask.as_mut_ptr(), saved_mask.len());
        if masked {
            for idx in n..target {
                if guard.workers[idx].retiring {
                    break;
                }
                if guard.workers[idx].spawned {
                    n = idx + 1;
                    continue;
                }
                if !live_thread_reserve() {
                    break;
                }
                guard.workers[idx].counted_live = true;
                let res = std::thread::Builder::new().stack_size(POOL_STACK_BYTES).spawn(move || worker_main(idx));
                if res.is_err() {
                    guard.workers[idx].counted_live = false;
                    live_thread_release();
                    break;
                }
                guard.workers[idx].spawned = true;
                guard.live += 1;
                n = idx + 1;
            }
            sift_par_host_sigmask_pop(saved_mask.as_ptr());
        }
        #[cfg(feature = "testing")]
        if guard.live > before {
            sift_pg_f2_scope::scope::store::pg_leaf::debug1_str(&format!(
                "sift test: spawned {} pthread helpers",
                guard.live - before
            ));
        }
        n as i32
    }
}
/// Waits until the helpers have ended the job. A cancel makes them stop early when `cancellable` is set.
fn finish(cancellable: bool) {
    let p = pool();
    let mut stopped = false;
    let mut guard = p.lock();
    while guard.finished_n < guard.active_n - 1 {
        let poll = Duration::from_millis(POOL_WAIT_POLL_MS);
        guard = p.cv_done.wait_timeout(guard, poll).unwrap_or_else(PoisonError::into_inner).0;
        if cancellable && !stopped && guard.finished_n < guard.active_n - 1 && sift_par_host_should_cancel() {
            stopped = true;
            let job = guard.job;
            drop(guard);
            if let Some(job) = job {
                job.stop();
            }
            guard = p.lock();
        }
    }
    p.busy_flag.store(false, Ordering::Release);
    let (leased, lease_shard) = (core::mem::take(&mut guard.leased), guard.lease_shard);
    let panicked = guard.panicked.take();
    drop(guard);
    if let Some(error) = panicked {
        sift_pg_base::kept::keep(error);
    }
    lease_give(lease_shard, leased);
    sift_par_host_aux_workers(-leased);
}
pub(crate) fn sift_rs_par_pool_proc_exit() {
    let p = pool();
    let mut guard = p.lock();
    guard.shutdown = true;
    p.shutdown_flag.store(true, Ordering::Release);
    for i in 0..(SIFT_PAR_MAX_THREADS - 1) {
        if guard.workers[i].spawned {
            p.cv_work[i].notify_one();
        }
    }
    while guard.live > 0 {
        guard = p.cv_done.wait(guard).unwrap_or_else(|e| e.into_inner());
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_par_pool_usable() -> bool {
    let p = pool();
    if p.shutdown_flag.load(Ordering::Acquire) {
        return false;
    }
    sift_par_host_usable()
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_par_pool_threads() -> c_int {
    let p = pool();
    {
        if !sift_par_pool_usable() || p.busy_flag.load(Ordering::Acquire) || !sift_par_host_parallel_scan_on() {
            return 1;
        }
        let mpw = sift_par_host_max_parallel_workers();
        if mpw <= 0 {
            return 1;
        }
        let mpg = sift_par_host_max_per_gather();
        mpg.min(mpw.min((SIFT_PAR_MAX_THREADS - 1) as i32)) + 1
    }
}
/// Lets up to `nthreads - 1` helpers run a job. The caller is worker 0.
///
/// # Safety
/// The functions must accept `ctx`, also from other threads, until [`wait`] or [`sift_par_pool_drain`] returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_pool_start(
    nthreads: c_int,
    run: SiftParJobFn,
    stop: SiftParStopFn,
    ctx: *mut c_void,
) {
    let p = pool();
    let (helpers, sh) = lease_take(nthreads - 1);
    if helpers > 0 {
        let mut reg = p.lock();
        let need_reg = !reg.exit_registered;
        if need_reg {
            reg.exit_registered = true;
        }
        drop(reg);
        if need_reg {
            sift_par_host_register_exit();
        }
    }
    let mut guard = p.lock();
    guard.lease_shard = sh;
    let leased = if helpers > 0 { pool_create_locked(&mut guard, helpers) } else { 0 };
    guard.leased = leased;
    lease_give(sh, helpers - leased);
    guard.job = Some(Job { run, stop, ctx });
    guard.active_n = leased + 1;
    guard.finished_n = 0;
    guard.epoch = guard.epoch.wrapping_add(1);
    p.busy_flag.store(true, Ordering::Release);
    for cv in p.cv_work.iter().take(leased.max(0) as usize) {
        cv.notify_one();
    }
    drop(guard);
    sift_par_host_aux_workers(leased);
}
/// Waits for the helpers. Fails after a cancel, and when a helper panicked.
pub(crate) fn wait() -> Result<(), SiftError> {
    finish(true);
    // SAFETY: a session calls this on its own thread, and the buffer is writable.
    call_host(|err| unsafe { sift_par_host_check_interrupts(err) })
}
pub extern "C" fn sift_par_pool_drain() {
    finish(false);
}
pub extern "C" fn sift_par_pool_busy() -> bool {
    pool().busy_flag.load(Ordering::Acquire)
}
#[cfg(feature = "testing")]
pub extern "C" fn sift_par_pool_live() -> c_int {
    pool().lock().live
}
pub(crate) fn sift_rs_par_pool_before_shmem_exit() {
    let p = pool();
    if p.busy_flag.load(Ordering::Acquire) {
        let job = p.lock().job;
        if let Some(job) = job {
            job.stop();
        }
        finish(false);
    }
    sift_rs_par_pool_proc_exit();
    p.lease_ptr.store(ptr::null_mut(), Ordering::Release);
    sift_par_host_lease_clear();
}
pub(crate) fn sift_rs_par_pool_fork_child() {
    POOL_PTR.store(Box::leak(Box::new(PoolState::new())), Ordering::Release);
}
pub(crate) fn sift_rs_test_par_pool_idle() -> bool {
    unsafe extern "C" fn idle_job(_worker: c_int, arg: *mut c_void) {
        let jobs = unsafe { &*(arg as *const AtomicU32) };
        jobs.fetch_add(1, Ordering::Relaxed);
    }
    unsafe extern "C" fn idle_stop(_arg: *mut c_void) {}
    let p = pool();
    let jobs = AtomicU32::new(0);
    let mut retired = true;
    {
        let mut guard = p.lock();
        guard.idle_seconds = 0;
    }
    for _ in 0..3 {
        if !retired {
            break;
        }
        unsafe {
            sift_par_pool_start(2, idle_job, idle_stop, ((&jobs as *const AtomicU32) as *mut u8).cast());
        }
        finish(false);
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut guard = p.lock();
        while guard.live > 0 {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let rem = deadline.saturating_duration_since(now);
            let (g, res) = p.cv_done.wait_timeout(guard, rem).unwrap_or_else(|e| e.into_inner());
            guard = g;
            if res.timed_out() {
                break;
            }
        }
        retired = guard.live == 0;
    }
    {
        let mut guard = p.lock();
        guard.idle_seconds = POOL_IDLE_SECONDS;
    }
    retired && jobs.load(Ordering::Relaxed) == 3
}
