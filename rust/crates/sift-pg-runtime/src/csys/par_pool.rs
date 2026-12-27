pub use crate::abi::consts::SIFT_PAR_MAX_THREADS;
pub(crate) use crate::crt::host::par::{
    sift_par_host_aux_workers, sift_par_host_check_interrupts, sift_par_host_colz_fini,
    sift_par_host_colz_init, sift_par_host_lease_clear, sift_par_host_lease_get,
    sift_par_host_max_parallel_workers, sift_par_host_max_per_gather, sift_par_host_my_procno,
    sift_par_host_parallel_scan_on, sift_par_host_register_exit, sift_par_host_should_cancel,
    sift_par_host_sigmask_pop, sift_par_host_sigmask_push, sift_par_host_usable,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering, fence};
use sift_abi::{SiftErrBuf, SiftStatus};
use std::sync::{Condvar, Mutex};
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
    fn_ptr: Option<SiftParJobFn>,
    stop_ptr: Option<SiftParStopFn>,
    ctx: usize,
    active_n: i32,
    finished_n: i32,
    idle_seconds: i32,
}
impl PoolInner {
    const fn new() -> Self {
        Self {
            workers: [WorkerSlot {
                spawned: false,
                retiring: false,
                counted_live: false,
            }; SIFT_PAR_MAX_THREADS - 1],
            live: 0,
            leased: 0,
            lease_shard: 0,
            exit_registered: false,
            shutdown: false,
            epoch: 0,
            fn_ptr: None,
            stop_ptr: None,
            ctx: 0,
            active_n: 0,
            finished_n: 0,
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
static POOL_PTR: AtomicPtr<PoolState> = AtomicPtr::new(ptr::null_mut());
#[inline]
fn pool() -> &'static PoolState {
    unsafe {
        let p = POOL_PTR.load(Ordering::Acquire);
        if !p.is_null() {
            return &*p;
        }
        let fresh = Box::into_raw(Box::new(PoolState::new()));
        match POOL_PTR.compare_exchange(ptr::null_mut(), fresh, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => &*fresh,
            Err(existing) => {
                drop(Box::from_raw(fresh));
                &*existing
            }
        }
    }
}
#[inline]
fn lease_get() -> *mut CParLease {
    let p = pool();
    let cached = p.lease_ptr.load(Ordering::Acquire);
    if !cached.is_null() {
        return cached;
    }
    let raw = sift_par_host_lease_get();
    if !raw.is_null() {
        p.lease_ptr.store(raw, Ordering::Release);
    }
    raw
}
#[inline]
fn lease_total_busy(l: *const CParLease) -> u32 {
    let mut sum = 0u32;
    let lease = unsafe { &*l };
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
    unsafe {
        let l = lease_get();
        let procno = sift_par_host_my_procno();
        let mpw = sift_par_host_max_parallel_workers();
        let sh = ((procno as u32) & ((PAR_LEASE_SHARDS as u32) - 1)) as usize;
        if l.is_null() || mpw <= 0 || want <= 0 {
            return (0, sh as i32);
        }
        let busy = lease_total_busy(l);
        let mut got = want.min((mpw - busy as i32).max(0));
        if got <= 0 {
            return (0, sh as i32);
        }
        let lease = &*l;
        lease.shard[sh].busy.fetch_add(got as u32, Ordering::SeqCst);
        fence(Ordering::SeqCst);
        let busy_after = lease_total_busy(l);
        if busy_after as i32 > mpw {
            let excess = got.min(busy_after as i32 - mpw);
            lease.shard[sh]
                .busy
                .fetch_sub(excess as u32, Ordering::SeqCst);
            got -= excess;
        }
        (got, sh as i32)
    }
}
fn lease_give(sh: i32, n: i32) {
    let l = pool().lease_ptr.load(Ordering::Acquire);
    if n > 0 && !l.is_null() {
        let idx = ((sh as u32) & ((PAR_LEASE_SHARDS as u32) - 1)) as usize;
        unsafe { &*l }.shard[idx]
            .busy
            .fetch_sub(n as u32, Ordering::SeqCst);
    }
}
fn live_thread_reserve() -> bool {
    let l = lease_get();
    if l.is_null() {
        return true;
    }
    let cap = cluster_live_cap();
    let lease = unsafe { &*l };
    let mut cur = lease.live_threads.load(Ordering::Relaxed);
    loop {
        if cur >= cap {
            lease.reap_epoch.fetch_add(1, Ordering::AcqRel);
            return false;
        }
        match lease.live_threads.compare_exchange_weak(
            cur,
            cur + 1,
            Ordering::AcqRel,
            Ordering::Relaxed,
        ) {
            Ok(_) => return true,
            Err(actual) => cur = actual,
        }
    }
}
fn live_thread_release() {
    let l = pool().lease_ptr.load(Ordering::Acquire);
    if !l.is_null() {
        unsafe { &*l }.live_threads.fetch_sub(1, Ordering::AcqRel);
    }
}
fn effective_idle_seconds(idle_seconds: i32) -> i32 {
    if idle_seconds == 0 {
        return 0;
    }
    let l = pool().lease_ptr.load(Ordering::Acquire);
    if !l.is_null() {
        let live = unsafe { &*l }.live_threads.load(Ordering::Relaxed);
        let mpw = sift_par_host_max_parallel_workers().max(1) as u32;
        if live > mpw {
            return idle_seconds.min(POOL_PRESSURE_IDLE_SEC);
        }
    }
    idle_seconds
}
fn worker_main(slot_idx: usize) {
    unsafe {
        let id = (slot_idx + 1) as c_int;
        let p = pool();
        let mut seen = 0u64;
        sift_par_host_colz_init();
        let mut guard = p.mu.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let l = p.lease_ptr.load(Ordering::Acquire);
            let reap_seen = if !l.is_null() {
                (&*l).reap_epoch.load(Ordering::Relaxed)
            } else {
                0
            };
            let wait_sec = effective_idle_seconds(guard.idle_seconds);
            let deadline = Instant::now() + Duration::from_secs(wait_sec.max(0) as u64);
            let mut timed_out = false;
            while !guard.shutdown
                && !(p.busy_flag.load(Ordering::Acquire)
                    && guard.epoch != seen
                    && id < guard.active_n)
                && !timed_out
            {
                let cur_l = p.lease_ptr.load(Ordering::Acquire);
                if !cur_l.is_null() {
                    if (&*cur_l).reap_epoch.load(Ordering::Relaxed) != reap_seen {
                        break;
                    }
                }
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let rem = deadline.saturating_duration_since(now);
                let (g, wait_res) = p.cv_work[slot_idx]
                    .wait_timeout(guard, rem)
                    .unwrap_or_else(|e| e.into_inner());
                guard = g;
                if wait_res.timed_out() {
                    timed_out = true;
                }
            }
            if guard.shutdown
                || !(p.busy_flag.load(Ordering::Acquire)
                    && guard.epoch != seen
                    && id < guard.active_n)
            {
                break;
            }
            seen = guard.epoch;
            let (fn_ptr, ctx) = (guard.fn_ptr, guard.ctx as *mut c_void);
            drop(guard);
            if let Some(f) = fn_ptr {
                f(id, ctx);
            }
            guard = p.mu.lock().unwrap_or_else(|e| e.into_inner());
            guard.finished_n += 1;
            if guard.finished_n == guard.active_n - 1 {
                p.cv_done.notify_one();
            }
        }
        guard.workers[slot_idx].retiring = true;
        drop(guard);
        sift_par_host_colz_fini();
        let mut guard = p.mu.lock().unwrap_or_else(|e| e.into_inner());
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
}
fn pool_create_locked(guard: &mut PoolInner, helpers: i32) -> i32 {
    unsafe {
        let mut n = 0usize;
        let target = (helpers.max(0) as usize).min(SIFT_PAR_MAX_THREADS - 1);
        while n < target && guard.workers[n].spawned && !guard.workers[n].retiring {
            n += 1;
        }
        if n == target || guard.workers[n].retiring {
            return n as i32;
        }
        #[cfg(feature = "testing")]
        let before = guard.live;
        let mut saved_mask = [0u8; 256];
        let masked = sift_par_host_sigmask_push(saved_mask.as_mut_ptr(), saved_mask.len());
        if masked {
            while n < target {
                if guard.workers[n].retiring {
                    break;
                }
                if guard.workers[n].spawned {
                    n += 1;
                    continue;
                }
                if !live_thread_reserve() {
                    break;
                }
                guard.workers[n].counted_live = true;
                let idx = n;
                let res = std::thread::Builder::new()
                    .stack_size(POOL_STACK_BYTES)
                    .spawn(move || worker_main(idx));
                if res.is_err() {
                    guard.workers[n].counted_live = false;
                    live_thread_release();
                    break;
                }
                guard.workers[n].spawned = true;
                guard.live += 1;
                n += 1;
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
fn pool_wait_impl(check_interrupts: bool, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let p = pool();
        let mut stopped = false;
        let mut guard = p.mu.lock().unwrap_or_else(|e| e.into_inner());
        while guard.finished_n < guard.active_n - 1 {
            let (g, _) = p
                .cv_done
                .wait_timeout(guard, Duration::from_millis(POOL_WAIT_POLL_MS))
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
            let want_cancel = check_interrupts && sift_par_host_should_cancel();
            if want_cancel && !stopped && guard.finished_n < guard.active_n - 1 {
                let (stop_ptr, ctx) = (guard.stop_ptr, guard.ctx as *mut c_void);
                stopped = true;
                if let Some(stop_fn) = stop_ptr {
                    drop(guard);
                    stop_fn(ctx);
                    guard = p.mu.lock().unwrap_or_else(|e| e.into_inner());
                }
            }
        }
        p.busy_flag.store(false, Ordering::Release);
        let (leased, lease_shard) = (guard.leased, guard.lease_shard);
        guard.leased = 0;
        drop(guard);
        lease_give(lease_shard, leased);
        sift_par_host_aux_workers(-leased);
        if check_interrupts {
            return sift_par_host_check_interrupts(err);
        }
        SiftStatus::Ok
    }
}
fn pool_stop_all() {
    let p = pool();
    let mut guard = p.mu.lock().unwrap_or_else(|e| e.into_inner());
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
pub(crate) unsafe extern "C" fn sift_rs_par_lease_init(lease: *mut CParLease) {
    if lease.is_null() {
        return;
    }
    let l = unsafe { &*lease };
    for sh in &l.shard {
        sh.busy.store(0, Ordering::Relaxed);
    }
    l.live_threads.store(0, Ordering::Relaxed);
    l.reap_epoch.store(0, Ordering::Relaxed);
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
        if !sift_par_pool_usable()
            || p.busy_flag.load(Ordering::Acquire)
            || !sift_par_host_parallel_scan_on()
        {
            return 1;
        }
        let mpw = sift_par_host_max_parallel_workers();
        if mpw <= 0 {
            return 1;
        }
        let mpg = sift_par_host_max_per_gather();
        mpg.min(mpw.min((SIFT_PAR_MAX_THREADS - 1) as c_int)) + 1
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_pool_start(
    nthreads: c_int,
    fn_ptr: SiftParJobFn,
    stop_ptr: SiftParStopFn,
    ctx: *mut c_void,
) {
    let p = pool();
    let (helpers, sh) = lease_take(nthreads - 1);
    if helpers > 0 {
        let mut reg = p.mu.lock().unwrap_or_else(|e| e.into_inner());
        let need_reg = !reg.exit_registered;
        if need_reg {
            reg.exit_registered = true;
        }
        drop(reg);
        if need_reg {
            sift_par_host_register_exit();
        }
    }
    let mut guard = p.mu.lock().unwrap_or_else(|e| e.into_inner());
    guard.lease_shard = sh;
    let leased = if helpers > 0 {
        pool_create_locked(&mut guard, helpers)
    } else {
        0
    };
    guard.leased = leased;
    lease_give(sh, helpers - leased);
    guard.fn_ptr = Some(fn_ptr);
    guard.stop_ptr = Some(stop_ptr);
    guard.ctx = ctx as usize;
    guard.active_n = leased + 1;
    guard.finished_n = 0;
    guard.epoch = guard.epoch.wrapping_add(1);
    p.busy_flag.store(true, Ordering::Release);
    for i in 0..(leased.max(0) as usize) {
        p.cv_work[i].notify_one();
    }
    drop(guard);
    sift_par_host_aux_workers(leased);
}
pub(crate) unsafe extern "C" fn sift_rs_par_pool_wait(err: *mut SiftErrBuf) -> SiftStatus {
    pool_wait_impl(true, err)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_par_pool_drain() {
    let _ = pool_wait_impl(false, ptr::null_mut());
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_par_pool_busy() -> bool {
    pool().busy_flag.load(Ordering::Acquire)
}
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_par_pool_live() -> c_int {
    pool().mu.lock().unwrap_or_else(|e| e.into_inner()).live
}
pub(crate) extern "C" fn sift_rs_par_pool_before_shmem_exit() {
    let p = pool();
    if p.busy_flag.load(Ordering::Acquire) {
        let guard = p.mu.lock().unwrap_or_else(|e| e.into_inner());
        let (stop_ptr, ctx) = (guard.stop_ptr, guard.ctx as *mut c_void);
        drop(guard);
        if let Some(stop_fn) = stop_ptr {
            unsafe { stop_fn(ctx) };
        }
        let _ = pool_wait_impl(false, ptr::null_mut());
    }
    pool_stop_all();
    p.lease_ptr.store(ptr::null_mut(), Ordering::Release);
    sift_par_host_lease_clear();
}
pub(crate) extern "C" fn sift_rs_par_pool_proc_exit() {
    pool_stop_all();
}
pub(crate) extern "C" fn sift_rs_par_pool_fork_child() {
    let fresh = Box::into_raw(Box::new(PoolState::new()));
    POOL_PTR.store(fresh, Ordering::Release);
}
pub(crate) extern "C" fn sift_rs_test_par_pool_idle() -> bool {
    unsafe extern "C" fn idle_job(_worker: c_int, arg: *mut c_void) {
        let jobs = unsafe { &*(arg as *const AtomicU32) };
        jobs.fetch_add(1, Ordering::Relaxed);
    }
    unsafe extern "C" fn idle_stop(_arg: *mut c_void) {}
    let p = pool();
    let jobs = AtomicU32::new(0);
    let mut retired = true;
    {
        let mut guard = p.mu.lock().unwrap_or_else(|e| e.into_inner());
        guard.idle_seconds = 0;
    }
    for _ in 0..3 {
        if !retired {
            break;
        }
        unsafe {
            sift_par_pool_start(
                2,
                idle_job,
                idle_stop,
                (&jobs as *const AtomicU32) as *mut c_void,
            );
        }
        let _ = pool_wait_impl(false, ptr::null_mut());
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut guard = p.mu.lock().unwrap_or_else(|e| e.into_inner());
        while guard.live > 0 {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let rem = deadline.saturating_duration_since(now);
            let (g, res) = p
                .cv_done
                .wait_timeout(guard, rem)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
            if res.timed_out() {
                break;
            }
        }
        retired = guard.live == 0;
    }
    {
        let mut guard = p.mu.lock().unwrap_or_else(|e| e.into_inner());
        guard.idle_seconds = POOL_IDLE_SECONDS;
    }
    retired && jobs.load(Ordering::Relaxed) == 3
}
