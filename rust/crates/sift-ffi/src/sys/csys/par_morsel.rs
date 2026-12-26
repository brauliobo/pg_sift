//! Live C-ABI cutover for `src/core/par/morsel.c` (deleted).
//!
//! Implements the unified parallel operator driver (`sift_rs_par_run`) covering
//! RANGE mode (guided morsel queue), RING mode (lock-free SPSC/MPMC work ring
//! with ordered leader settlement and backend replay), phase 2 parallel
//! partition execution, and clean error/overflow teardown with zero `siglongjmp`
//! across Rust stack frames.

use crate::st_try;
pub(crate) use crate::sys::crt::host::par_host::{
    sift_par_host_alloc_morsel_queue, sift_par_host_call_fallback, sift_par_host_call_feed,
    sift_par_host_call_finish, sift_par_host_call_may_feed, sift_par_host_call_overflow_drain,
    sift_par_host_call_release, sift_par_host_call_seal, sift_par_host_check_interrupts,
    sift_par_host_interrupt_pending,
};
use core::ffi::{c_int, c_void};
use core::mem::offset_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shm::morsel::MORSEL_LANES;

use crate::abi::consts::SIFT_ERR_ARENA_FULL;
use crate::pg::externs::sift_par_host_pfree;
use crate::sys::csys::par_pool::{
    SIFT_PAR_MAX_THREADS, sift_par_pool_busy, sift_par_pool_drain, sift_par_pool_start,
    sift_rs_par_pool_wait,
};
use crate::sys::runtime::shm_morsel::{
    CMorsel, CMorselQueue, sift_morsel_claim, sift_rs_morsel_init_weighted,
};
use crate::sys::runtime::shm_par::{
    CShmArena, CShmErr, CShmErrLatch, sift_errlatch_get, sift_errlatch_init, sift_errlatch_peek,
    sift_errlatch_post,
};

pub const SIFT_PAR_RING_MAX: usize = 512;
const _: () = assert!(SIFT_PAR_RING_MAX == 2 * SIFT_PAR_MAX_THREADS);
pub const SIFT_PAR_MODE_RANGE: u32 = 0;
pub const SIFT_PAR_MODE_RING: u32 = 1;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_ERR_SERIAL;
const SIFT_ERR_WORK_MEM: u32 = 8;

const RING_POLL_MS: u64 = 50;
const RING_RUN: u8 = 0;
const RING_DONE: u8 = 1;
const RING_REPLAY: u8 = 2;
const RING_FAILED: u8 = 3;

/// Exact C-ABI mirror of `SiftParThreadArenas` in `src/core/par/morsel.h`.
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CParThreadArenas {
    pub scratch: CShmArena,
    pub state: CShmArena,
    pub work: CShmArena,
}

/// Exact C-ABI mirror of `SiftParArenas` in `src/core/par/morsel.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CParArenas {
    pub n: u32,
    pub w: [CParThreadArenas; SIFT_PAR_MAX_THREADS],
}

/// Exact C-ABI mirror of `SiftParRange` in `src/core/par/morsel.h`.
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CParRange {
    pub lo: u32,
    pub hi: u32,
}

/// Exact C-ABI mirror of `SiftParCfg` in `src/core/par/morsel.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CParCfg {
    pub mode: u32,
    pub nthreads: u32,
    pub items: u32,
    pub ring_slots: u32,
}

pub(crate) type FeedSlotFn = unsafe extern "C" fn(*mut c_void, u32) -> bool;
pub(crate) type ReleaseSlotFn = unsafe extern "C" fn(*mut c_void, u32);
pub(crate) type MayFeedFn = unsafe extern "C" fn(*mut c_void) -> bool;
pub(crate) type FallbackItemFn = unsafe extern "C" fn(*mut c_void, u32);
type Phase1Fn = unsafe extern "C" fn(
    *mut c_void,
    c_int,
    u32,
    u32,
    *mut CShmArena,
    *mut u32,
    *mut CShmErr,
) -> bool;
type PrepareFn = unsafe extern "C" fn(*mut c_void, c_int, *mut CShmErr) -> bool;
pub(crate) type SealFn = unsafe extern "C" fn(*mut c_void, *mut u32, *mut CShmErr) -> bool;
type Phase2Fn = unsafe extern "C" fn(*mut c_void, c_int, u32, *mut CShmArena, *mut CShmErr) -> bool;
pub(crate) type FinishFn = unsafe extern "C" fn(*mut c_void);
pub(crate) type OverflowDrainFn = unsafe extern "C" fn(*mut c_void, *const CParRange, u32);

/// Exact C-ABI mirror of `SiftParOps` in `src/core/par/morsel.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CParOps {
    pub feed_slot: Option<FeedSlotFn>,
    pub release_slot: Option<ReleaseSlotFn>,
    pub may_feed: Option<MayFeedFn>,
    pub release_emits: bool,
    pub fallback_item: Option<FallbackItemFn>,
    pub phase1: Option<Phase1Fn>,
    pub prepare: Option<PrepareFn>,
    pub seal: Option<SealFn>,
    pub phase2: Option<Phase2Fn>,
    pub finish: Option<FinishFn>,
    pub overflow_drain: Option<OverflowDrainFn>,
}

/// Exact size of a `SiftMorselQueue` for `n_parts` parts.
#[unsafe(no_mangle)]
pub extern "C" fn sift_morsel_size(n_parts: u32) -> usize {
    offset_of!(CMorselQueue, part_start)
        .saturating_add(((n_parts as usize) + 1).saturating_mul(core::mem::size_of::<u32>()))
}

struct MorselRing {
    mu: Mutex<()>,
    cv_work: Condvar,
    cv_reclaim: Condvar,
    slots: u32,
    published: AtomicU32,
    claimed: AtomicU32,
    released: AtomicU32,
    eof: AtomicBool,
    helpers_waiting: AtomicU32,
    leader_waiting: AtomicBool,
    state: [AtomicU8; SIFT_PAR_RING_MAX],
}

impl MorselRing {
    fn new(slots: u32) -> Self {
        Self {
            mu: Mutex::new(()),
            cv_work: Condvar::new(),
            cv_reclaim: Condvar::new(),
            slots,
            published: AtomicU32::new(0),
            claimed: AtomicU32::new(0),
            released: AtomicU32::new(0),
            eof: AtomicBool::new(false),
            helpers_waiting: AtomicU32::new(0),
            leader_waiting: AtomicBool::new(false),
            state: core::array::from_fn(|_| AtomicU8::new(RING_RUN)),
        }
    }

    #[inline]
    fn try_claim(&self) -> Option<u32> {
        let mut c = self.claimed.load(Ordering::Relaxed);
        loop {
            let pub_n = self.published.load(Ordering::Acquire);
            if c >= pub_n {
                return None;
            }
            match self
                .claimed
                .compare_exchange_weak(c, c + 1, Ordering::AcqRel, Ordering::Relaxed)
            {
                Ok(_) => return Some(c),
                Err(actual) => c = actual,
            }
        }
    }
}

struct ParRun {
    ops: CParOps,
    ctx: *mut c_void,
    ar: *mut CParArenas,
    q: *mut CMorselQueue,
    ring: Option<Box<MorselRing>>,
    mode: u32,
    completed: bool,
    nthreads: i32,
    lt: CShmErrLatch,
    halt: AtomicBool,
    next_part: AtomicU32,
    nparts: u32,
    left: [AtomicU64; SIFT_PAR_MAX_THREADS],
    err_buf: *mut SiftErrBuf,
    leader_status: AtomicU32,
}

impl ParRun {
    #[inline]
    fn leader_err(&self) -> SiftStatus {
        SiftStatus::from_u32(self.leader_status.load(Ordering::Relaxed))
    }

    #[inline]
    fn halted(&self) -> bool {
        // SAFETY: `self.lt` is initialized before any thread accesses it.
        self.halt.load(Ordering::Relaxed) || unsafe { sift_errlatch_peek(&self.lt) }
    }

    fn run_halt(&self) {
        self.halt.store(true, Ordering::Relaxed);
        if self.mode == SIFT_PAR_MODE_RING
            && self.nthreads > 1
            && let Some(ref g) = self.ring
        {
            let _guard = g.mu.lock().unwrap_or_else(|e| e.into_inner());
            g.cv_work.notify_all();
            g.cv_reclaim.notify_one();
        }
    }

    fn fail(&self, err: &CShmErr) {
        // SAFETY: `self.lt` is valid for the duration of the run.
        unsafe { sift_errlatch_post(&self.lt as *const CShmErrLatch as *mut CShmErrLatch, err) };
        self.run_halt();
    }

    #[inline]
    fn record_leader_err(&self, st: SiftStatus) -> bool {
        if st != SiftStatus::Ok {
            self.leader_status.store(st as u32, Ordering::Relaxed);
            self.run_halt();
            return true;
        }
        false
    }

    #[inline]
    fn check_leader_interrupts(&self) -> bool {
        // SAFETY: `sift_par_host_check_interrupts` wraps `CHECK_FOR_INTERRUPTS` in `SIFT_HOST_TRY`.
        let st = unsafe { sift_par_host_check_interrupts(self.err_buf) };
        self.record_leader_err(st)
    }

    #[inline]
    fn scratch_arena(&self, t: i32) -> *mut CShmArena {
        // SAFETY: `t` is in `0..self.nthreads <= ar.n`.
        unsafe { &mut (*self.ar).w[t as usize].scratch as *mut CShmArena }
    }

    #[inline]
    fn work_arena(&self, t: i32) -> *mut CShmArena {
        // SAFETY: `t` is in `0..self.nthreads <= ar.n`.
        unsafe { &mut (*self.ar).w[t as usize].work as *mut CShmArena }
    }

    fn phase1_loop(&self, t: i32) {
        let scratch = self.scratch_arena(t);
        let Some(phase1) = self.ops.phase1 else {
            return;
        };
        let mut m = CMorsel {
            part: 0,
            first: 0,
            n: 0,
            stolen: false,
        };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        while !self.halted() && unsafe { sift_morsel_claim(self.q, t as u32, &mut m) } {
            let mut done = 0u32;
            let mut err = zero_shm_err();
            // SAFETY: thread `t` exclusively owns its scratch arena.
            unsafe { (*scratch).used = 0 };
            // SAFETY: operator `phase1` is thread-safe and never calls PG.
            let ok = unsafe {
                phase1(
                    self.ctx,
                    t,
                    m.first,
                    m.first + m.n,
                    scratch,
                    &mut done,
                    &mut err,
                )
            };
            if !ok {
                let lo = (m.first + done) as u64;
                let hi = (m.first + m.n) as u64;
                self.left[t as usize].store(lo | (hi << 32), Ordering::Relaxed);
                self.fail(&err);
                return;
            }
            if t == 0 && self.check_leader_interrupts() {
                return;
            }
        }
    }

    fn ring_item(&self, t: i32, item: u32) -> u8 {
        let scratch = self.scratch_arena(t);
        let Some(phase1) = self.ops.phase1 else {
            return RING_DONE;
        };
        let mut err = zero_shm_err();
        let mut done = 0u32;
        // SAFETY: thread `t` exclusively owns its scratch arena.
        unsafe { (*scratch).used = 0 };
        // SAFETY: operator `phase1` is thread-safe and never calls PG.
        if unsafe { phase1(self.ctx, t, item, item + 1, scratch, &mut done, &mut err) } {
            return RING_DONE;
        }
        if err.code == SIFT_ERR_ARENA_FULL || err.code == SIFT_ERR_SERIAL {
            return RING_REPLAY;
        }
        self.fail(&err);
        RING_FAILED
    }

    fn ring_settle_item(&self, item: u32, replay: bool) -> bool {
        if replay && let Some(fb) = self.ops.fallback_item {
            // SAFETY: host callback wraps `fallback_item` in `SIFT_HOST_TRY`.
            let st = unsafe { sift_par_host_call_fallback(fb, self.ctx, item, self.err_buf) };
            if self.record_leader_err(st) {
                return false;
            }
        }
        if let Some(rel) = self.ops.release_slot {
            // SAFETY: host callback wraps `release_slot` in `SIFT_HOST_TRY`.
            let st = unsafe { sift_par_host_call_release(rel, self.ctx, item, self.err_buf) };
            if self.record_leader_err(st) {
                return false;
            }
        }
        true
    }

    fn ring_helper(&self, t: i32) {
        let Some(ref g) = self.ring else {
            return;
        };
        while !self.halted() {
            let eof = g.eof.load(Ordering::Acquire);
            if let Some(item) = g.try_claim() {
                let st = self.ring_item(t, item);
                g.state[(item % g.slots) as usize].store(st, Ordering::SeqCst);
                if g.leader_waiting.load(Ordering::SeqCst) {
                    let _guard = g.mu.lock().unwrap_or_else(|e| e.into_inner());
                    g.cv_reclaim.notify_one();
                }
                continue;
            }
            if eof {
                break;
            }
            let mut guard = g.mu.lock().unwrap_or_else(|e| e.into_inner());
            g.helpers_waiting.fetch_add(1, Ordering::SeqCst);
            while !self.halted()
                && !g.eof.load(Ordering::Acquire)
                && g.claimed.load(Ordering::Acquire) >= g.published.load(Ordering::SeqCst)
            {
                guard = g.cv_work.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            g.helpers_waiting.fetch_sub(1, Ordering::SeqCst);
            drop(guard);
        }
    }

    fn ring_reclaim(&self) -> bool {
        let (mut rel, pub_n, slots) = {
            let Some(ref g) = self.ring else {
                return true;
            };
            (
                g.released.load(Ordering::Relaxed),
                g.published.load(Ordering::Relaxed),
                g.slots,
            )
        };
        while rel < pub_n {
            let st = {
                let Some(ref g) = self.ring else {
                    return true;
                };
                g.state[(rel % slots) as usize].load(Ordering::Acquire)
            };
            if st == RING_RUN || st == RING_FAILED {
                break;
            }
            if !self.ring_settle_item(rel, st == RING_REPLAY) {
                return false;
            }
            rel += 1;
            if let Some(ref g) = self.ring {
                g.released.store(rel, Ordering::Release);
            }
        }
        true
    }

    fn ring_may_feed(&self) -> Option<bool> {
        let Some(mf) = self.ops.may_feed else {
            return Some(true);
        };
        let mut out = false;
        // SAFETY: host callback wraps `may_feed` in `SIFT_HOST_TRY`.
        let st = unsafe { sift_par_host_call_may_feed(mf, self.ctx, &mut out, self.err_buf) };
        if self.record_leader_err(st) {
            return None;
        }
        Some(out)
    }

    fn ring_wait(&self) -> bool {
        if let Some(ref g) = self.ring {
            let guard = g.mu.lock().unwrap_or_else(|e| e.into_inner());
            g.leader_waiting.store(true, Ordering::SeqCst);
            let rel = g.released.load(Ordering::Relaxed);
            let pub_n = g.published.load(Ordering::Relaxed);
            let ready =
                rel < pub_n && g.state[(rel % g.slots) as usize].load(Ordering::SeqCst) != RING_RUN;
            if !self.halted() && !ready {
                let _ = g
                    .cv_reclaim
                    .wait_timeout(guard, Duration::from_millis(RING_POLL_MS));
            } else {
                drop(guard);
            }
            g.leader_waiting.store(false, Ordering::Relaxed);
        }
        // SAFETY: reads PG `InterruptPending` global.
        if unsafe { sift_par_host_interrupt_pending() } {
            return !self.check_leader_interrupts();
        }
        true
    }

    fn ring_leader(&self) {
        let Some(feed_fn) = self.ops.feed_slot else {
            return;
        };
        while !self.halted() {
            if !self.ring_reclaim() {
                return;
            }
            let (pub_n, rel, slots, is_eof) = {
                let Some(ref g) = self.ring else {
                    return;
                };
                (
                    g.published.load(Ordering::Relaxed),
                    g.released.load(Ordering::Relaxed),
                    g.slots,
                    g.eof.load(Ordering::Relaxed),
                )
            };
            let can_feed = if !is_eof && pub_n.wrapping_sub(rel) < slots {
                match self.ring_may_feed() {
                    Some(v) => v,
                    None => return,
                }
            } else {
                false
            };

            if can_feed {
                if self.check_leader_interrupts() {
                    return;
                }
                let mut made = false;
                // SAFETY: host callback wraps `feed_slot` in `SIFT_HOST_TRY`.
                let st = unsafe {
                    sift_par_host_call_feed(feed_fn, self.ctx, pub_n, &mut made, self.err_buf)
                };
                if self.record_leader_err(st) {
                    return;
                }
                if let Some(ref g) = self.ring {
                    if made {
                        g.state[(pub_n % slots) as usize].store(RING_RUN, Ordering::Relaxed);
                        g.published.store(pub_n + 1, Ordering::SeqCst);
                        if g.helpers_waiting.load(Ordering::SeqCst) > 0 {
                            let _guard = g.mu.lock().unwrap_or_else(|e| e.into_inner());
                            g.cv_work.notify_one();
                        }
                    } else {
                        g.eof.store(true, Ordering::Release);
                        let _guard = g.mu.lock().unwrap_or_else(|e| e.into_inner());
                        g.cv_work.notify_all();
                    }
                }
            } else if let Some(item) = self.ring.as_ref().and_then(|g| g.try_claim()) {
                let st = self.ring_item(0, item);
                if let Some(ref g) = self.ring {
                    g.state[(item % g.slots) as usize].store(st, Ordering::Release);
                }
            } else if is_eof && rel == pub_n {
                break;
            } else if !self.ring_wait() {
                return;
            }
        }
    }

    fn ring_inline(&self) {
        let Some(feed_fn) = self.ops.feed_slot else {
            return;
        };
        let mut item = 0u32;
        while !self.halted() {
            if self.check_leader_interrupts() {
                return;
            }
            let mut made = false;
            // SAFETY: host callback wraps `feed_slot` in `SIFT_HOST_TRY`.
            let st = unsafe {
                sift_par_host_call_feed(feed_fn, self.ctx, item, &mut made, self.err_buf)
            };
            if self.record_leader_err(st) || !made {
                return;
            }
            let rstate = self.ring_item(0, item);
            if let Some(ref g) = self.ring {
                g.published.store(item + 1, Ordering::Relaxed);
                g.state[(item % g.slots) as usize].store(rstate, Ordering::Relaxed);
            }
            if rstate == RING_FAILED {
                break;
            }
            if !self.ring_settle_item(item, rstate == RING_REPLAY) {
                return;
            }
            if let Some(ref g) = self.ring {
                g.released.store(item + 1, Ordering::Relaxed);
            }
            item = item.wrapping_add(1);
        }
    }

    fn ring_close(&self, replay: bool) {
        // SAFETY: `self.lt` is initialized.
        let latch_set = unsafe { sift_errlatch_peek(&self.lt) };
        if self.ops.release_emits && (!self.completed || latch_set) {
            return;
        }
        let (mut rel, pub_n, slots) = {
            let Some(ref g) = self.ring else {
                return;
            };
            (
                g.released.load(Ordering::Relaxed),
                g.published.load(Ordering::Relaxed),
                g.slots,
            )
        };
        while rel < pub_n {
            let st = {
                let Some(ref g) = self.ring else {
                    return;
                };
                g.state[(rel % slots) as usize].load(Ordering::Relaxed)
            };
            if !self.ring_settle_item(rel, replay && st != RING_DONE) {
                return;
            }
            rel += 1;
        }
        if let Some(ref g) = self.ring {
            g.released.store(rel, Ordering::Relaxed);
        }
    }

    fn phase2_loop(&self, t: i32) {
        let work = self.work_arena(t);
        let Some(phase2) = self.ops.phase2 else {
            return;
        };
        while !self.halted() {
            let part = self.next_part.fetch_add(1, Ordering::Relaxed);
            if part >= self.nparts {
                return;
            }
            // SAFETY: thread `t` exclusively owns its work arena.
            let mark = unsafe { (*work).used };
            let mut err = zero_shm_err();
            // SAFETY: operator `phase2` is thread-safe and never calls PG.
            let ok = unsafe { phase2(self.ctx, t, part, work, &mut err) };
            // SAFETY: rewinds thread `t`'s work arena back to `mark`.
            unsafe { (*work).used = mark };
            if !ok {
                self.fail(&err);
                return;
            }
            if t == 0 && self.check_leader_interrupts() {
                return;
            }
        }
    }

    fn job_prepare(&self) {
        let Some(prepare) = self.ops.prepare else {
            return;
        };
        while !self.halted() {
            let t = self.next_part.fetch_add(1, Ordering::Relaxed);
            if t >= self.nthreads as u32 {
                return;
            }
            let mut err = zero_shm_err();
            // SAFETY: operator `prepare` is thread-safe and never calls PG.
            if !unsafe { prepare(self.ctx, t as c_int, &mut err) } {
                self.fail(&err);
            }
        }
    }

    fn leftover(&self, out: &mut [CParRange; SIFT_PAR_MAX_THREADS + MORSEL_LANES]) -> u32 {
        if self.mode == SIFT_PAR_MODE_RING {
            return 0;
        }
        let mut n = 0usize;
        for t in 0..(self.nthreads as usize) {
            let packed = self.left[t].load(Ordering::Relaxed);
            let lo = packed as u32;
            let hi = (packed >> 32) as u32;
            if lo < hi {
                out[n] = CParRange { lo, hi };
                n += 1;
            }
        }
        if !self.q.is_null() {
            // SAFETY: all workers are joined; `self.q` is valid.
            let q = unsafe { &*self.q };
            let n_lanes = (q.n_lanes as usize).min(MORSEL_LANES);
            for l in 0..n_lanes {
                let cur = q.lanes[l].cursor.load(Ordering::Relaxed);
                if cur < q.lanes[l].end {
                    out[n] = CParRange {
                        lo: cur,
                        hi: q.lanes[l].end,
                    };
                    n += 1;
                }
            }
        }
        n as u32
    }

    fn overflowed(&self) -> bool {
        let mut err = zero_shm_err();
        // SAFETY: `self.lt` is initialized and workers are drained.
        let got = unsafe { sift_errlatch_get(&self.lt, &mut err) };
        got && err.code == SIFT_ERR_WORK_MEM && self.ops.overflow_drain.is_some()
    }
}

#[inline]
const fn zero_shm_err() -> CShmErr {
    CShmErr {
        code: 0,
        arg0: 0,
        arg1: 0,
        hint: ptr::null(),
        msg: [0u8; 96],
    }
}

unsafe extern "C" fn tramp_phase1(worker: c_int, arg: *mut c_void) {
    // SAFETY: `arg` points to stack-owned `ParRun` alive until pool wait/drain completes.
    let r = unsafe { &*(arg as *const ParRun) };
    if r.mode == SIFT_PAR_MODE_RING {
        r.ring_helper(worker);
    } else {
        r.phase1_loop(worker);
    }
}

unsafe extern "C" fn tramp_prepare(_worker: c_int, arg: *mut c_void) {
    // SAFETY: `arg` points to live `ParRun`.
    let r = unsafe { &*(arg as *const ParRun) };
    r.job_prepare();
}

unsafe extern "C" fn tramp_phase2(worker: c_int, arg: *mut c_void) {
    // SAFETY: `arg` points to live `ParRun`.
    let r = unsafe { &*(arg as *const ParRun) };
    r.phase2_loop(worker);
}

unsafe extern "C" fn tramp_stop(arg: *mut c_void) {
    // SAFETY: `arg` points to live `ParRun`.
    let r = unsafe { &*(arg as *const ParRun) };
    r.run_halt();
}

fn run_phase_with_pool(
    r: &ParRun,
    helper_job: unsafe extern "C" fn(c_int, *mut c_void),
    leader_fn: fn(&ParRun),
) -> bool {
    let raw = (r as *const ParRun) as *mut c_void;
    if r.nthreads > 1 {
        // SAFETY: `r` outlives the pool wait/drain at the end of `run_phase_with_pool` and `sift_rs_par_run`.
        unsafe { sift_par_pool_start(r.nthreads, helper_job, tramp_stop, raw) };
    }
    leader_fn(r);
    if r.nthreads > 1 {
        if r.leader_err() != SiftStatus::Ok {
            r.run_halt();
            sift_par_pool_drain();
            return false;
        }
        // SAFETY: checks interrupts via `SIFT_HOST_TRY` after joining helpers.
        let st = unsafe { sift_rs_par_pool_wait(r.err_buf) };
        if r.record_leader_err(st) {
            return false;
        }
    }
    r.leader_err() == SiftStatus::Ok
}

fn leader_phase1(r: &ParRun) {
    if r.mode == SIFT_PAR_MODE_RING {
        if r.nthreads == 1 {
            r.ring_inline();
        } else {
            r.ring_leader();
        }
    } else {
        r.phase1_loop(0);
    }
}

fn leader_prepare(r: &ParRun) {
    r.job_prepare();
}

fn leader_phase2(r: &ParRun) {
    r.phase2_loop(0);
}

/// Runs a parallel operator across `cfg.nthreads` threads.
///
/// On return:
/// - `*out_rethrow_worker = true`: C shim must call `sift_err_rethrow(rel, out_worker_err)`.
/// - `*out_ok`: the boolean return value of `sift_par_run` (`true` = finished, `false` = overflow drained).
/// - Return `SiftStatus != Ok`: a host callback raised a PG error; C `SIFT_RS_CALL` rethrows it.
///
/// # Safety
/// All pointer arguments must be valid for the duration of the call.
pub(crate) unsafe extern "C" fn sift_rs_par_run(
    cfg: *const CParCfg,
    ops: *const CParOps,
    ctx: *mut c_void,
    arenas: *mut CParArenas,
    out_ok: *mut bool,
    out_rethrow_worker: *mut bool,
    out_worker_err: *mut CShmErr,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller passes valid non-null pointers.
    let cfg_ref = unsafe { &*cfg };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let ops_val = unsafe { *ops };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *out_ok = true;
        *out_rethrow_worker = false;
    }

    let mut run = ParRun {
        ops: ops_val,
        ctx,
        ar: arenas,
        q: ptr::null_mut(),
        ring: None,
        mode: cfg_ref.mode,
        completed: false,
        nthreads: cfg_ref.nthreads as i32,
        lt: CShmErrLatch {
            state: AtomicU32::new(0),
            first: zero_shm_err(),
        },
        halt: AtomicBool::new(false),
        next_part: AtomicU32::new(0),
        nparts: 0,
        left: core::array::from_fn(|_| AtomicU64::new(0)),
        err_buf: err,
        leader_status: AtomicU32::new(0),
    };
    // SAFETY: initializes `run.lt`.
    unsafe { sift_errlatch_init(&mut run.lt) };

    if cfg_ref.mode == SIFT_PAR_MODE_RING {
        let slots = if cfg_ref.ring_slots > 0 {
            cfg_ref.ring_slots
        } else {
            (2 * cfg_ref.nthreads).min(SIFT_PAR_RING_MAX as u32)
        };
        run.ring = Some(Box::new(MorselRing::new(slots)));
    } else {
        let mut q_ptr: *mut CMorselQueue = ptr::null_mut();
        // SAFETY: allocates aligned morsel queue in PG `CurrentMemoryContext` inside `SIFT_HOST_TRY`.
        st_try!(unsafe { sift_par_host_alloc_morsel_queue(sift_morsel_size(1), &mut q_ptr, err) });
        run.q = q_ptr;
        let items = cfg_ref.items;
        // SAFETY: `run.q` is freshly allocated with `sift_morsel_size(1)` bytes.
        let _ = unsafe {
            sift_rs_morsel_init_weighted(run.q, 1, &items, ptr::null(), cfg_ref.nthreads)
        };
    }

    // Run phases with guaranteed pool drain & ring cleanup on any error.
    let mut phases_ok = run_phase_with_pool(&run, tramp_phase1, leader_phase1);
    if phases_ok
        && !run.halted()
        && let Some(seal_fn) = run.ops.seal
    {
        let mut serr = zero_shm_err();
        let mut sealed = false;
        // SAFETY: wraps leader `seal` callback in `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_par_host_call_seal(
                seal_fn,
                run.ctx,
                &mut run.nparts,
                &mut serr,
                &mut sealed,
                run.err_buf,
            )
        };
        if run.record_leader_err(st) {
            phases_ok = false;
        } else if !sealed {
            run.fail(&serr);
        }
    }
    if phases_ok && run.nparts > 0 && run.ops.prepare.is_some() && !run.halted() {
        phases_ok = run_phase_with_pool(&run, tramp_prepare, leader_prepare);
        run.next_part.store(0, Ordering::Relaxed);
    }
    if phases_ok && run.nparts > 0 && !run.halted() {
        phases_ok = run_phase_with_pool(&run, tramp_phase2, leader_phase2);
    }
    if phases_ok {
        run.completed = true;
    }

    // Equivalent of PG_FINALLY: drain any busy helpers, close ring unless completed+overflowed.
    if run.nthreads > 1 && sift_par_pool_busy() {
        run.run_halt();
        sift_par_pool_drain();
    }
    if run.mode == SIFT_PAR_MODE_RING && !(run.completed && run.overflowed()) {
        run.ring_close(false);
    }

    if run.leader_err() != SiftStatus::Ok {
        if !run.q.is_null() {
            // SAFETY: frees `run.q` allocated in `CurrentMemoryContext`.
            unsafe { sift_par_host_pfree(run.q as *mut c_void) };
        }
        return run.leader_err();
    }

    let mut werr = zero_shm_err();
    // SAFETY: all workers are joined; reading latch is race-free.
    if unsafe { sift_errlatch_get(&run.lt, &mut werr) } {
        if werr.code != SIFT_ERR_WORK_MEM || run.ops.overflow_drain.is_none() {
            if !run.q.is_null() {
                // SAFETY: frees `run.q` before C rethrows `werr`.
                unsafe { sift_par_host_pfree(run.q as *mut c_void) };
            }
            // SAFETY: caller provides writable `out_rethrow_worker` and `out_worker_err`.
            unsafe {
                *out_worker_err = werr;
                *out_rethrow_worker = true;
            }
            return SiftStatus::Ok;
        }
        if run.mode == SIFT_PAR_MODE_RING {
            run.ring_close(true);
            if run.leader_err() != SiftStatus::Ok {
                if !run.q.is_null() {
                    // SAFETY: frees `run.q`.
                    unsafe { sift_par_host_pfree(run.q as *mut c_void) };
                }
                return run.leader_err();
            }
        }
        let mut left = [CParRange::default(); SIFT_PAR_MAX_THREADS + MORSEL_LANES];
        let nleft = run.leftover(&mut left);
        if let Some(drain_fn) = run.ops.overflow_drain {
            // SAFETY: wraps leader `overflow_drain` callback in `SIFT_HOST_TRY`.
            let st = unsafe {
                sift_par_host_call_overflow_drain(
                    drain_fn,
                    run.ctx,
                    left.as_ptr(),
                    nleft,
                    run.err_buf,
                )
            };
            if st != SiftStatus::Ok {
                return free_q_and_status(run.q.cast(), st);
            }
        }
        return finish_morsel_q(run.q.cast(), out_ok, false);
    }

    if let Some(finish_fn) = run.ops.finish {
        // SAFETY: wraps leader `finish` callback in `SIFT_HOST_TRY`.
        let st = unsafe { sift_par_host_call_finish(finish_fn, run.ctx, run.err_buf) };
        if st != SiftStatus::Ok {
            return free_q_and_status(run.q.cast(), st);
        }
    }
    finish_morsel_q(run.q.cast(), out_ok, true)
}

#[inline]
fn free_q_and_status(q: *mut c_void, st: SiftStatus) -> SiftStatus {
    if !q.is_null() {
        // SAFETY: frees `q` allocated in PG context.
        unsafe { sift_par_host_pfree(q) };
    }
    st
}

#[inline]
fn finish_morsel_q(q: *mut c_void, out_ok: *mut bool, ok: bool) -> SiftStatus {
    // SAFETY: caller provided writable `out_ok`.
    unsafe { *out_ok = ok };
    free_q_and_status(q, SiftStatus::Ok)
}
